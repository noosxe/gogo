//! The `apps` route's one installed game and the helpers to bind it and read its row.

use gogo_gui_testkit::FixtureScope;
use gogo_skin::expr::Scope as _;
use gogo_skin::{ArgValue, Binding, Bound, Mode, PopupContent, SkinPackage, UiState, Value};
use gogo_ui_ir::Role;

/// The title of the installed game of the `apps` route.
pub const TITLE: &str = "Example Quest";

/// The fixture on the `apps` route.
pub fn apps_scope() -> FixtureScope {
    let mut scope = FixtureScope::new();
    scope.set_route("apps", None);
    scope
}

/// A copy of the record `value` with `field` set.
pub fn with(value: &Value, field: &str, to: Value) -> Value {
    let Value::Map(m) = value else {
        panic!("not a record")
    };
    let mut m = m.clone();
    m.insert(field.to_owned(), to);
    Value::Map(m)
}

pub fn field<'a>(value: &'a Value, name: &str) -> &'a Value {
    match value {
        Value::Map(m) => &m[name],
        other => panic!("not a record: {other:?}"),
    }
}

pub fn items(scope: &FixtureScope, name: &str) -> Vec<Value> {
    match scope.var(name) {
        Some(Value::List(l)) => l.clone(),
        other => panic!("{name} is {other:?}"),
    }
}

/// The `apps` route with one installed game, in `status`, and the queue's jobs for it:
/// each a kind and a state.
pub fn app(status: &str, jobs: &[(&str, &str)]) -> FixtureScope {
    let mut scope = apps_scope();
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

/// The accessible names of the buttons in view, in order.
pub fn buttons_in_view(bound: &Bound) -> Vec<String> {
    bound
        .tree
        .iter()
        .filter_map(|id| bound.tree.get(id))
        .filter(|n| matches!(n.a11y.role, Role::Button | Role::MenuButton))
        .filter_map(|n| n.a11y.name.clone())
        // The two for orphaned games are the page's, not a row's.
        .filter(|n| !n.contains("orphaned"))
        .collect()
}

/// What the row's menu offers: each entry's name, action and arguments.
pub fn menu(bound: &Bound) -> Vec<(String, &'static str, Vec<String>)> {
    let PopupContent::Menu(entries) = &bound.popups.first().expect("the menu").content else {
        panic!("not a menu")
    };
    entries
        .iter()
        .map(|e| {
            let call = bound
                .actions
                .get(e.action.expect("an action"))
                .expect("a call");
            let args = call
                .args
                .iter()
                .map(|a| match &a.value {
                    ArgValue::Value(v) => v.display(),
                    other => panic!("{other:?}"),
                })
                .collect();
            (e.name.clone(), call.spec.name, args)
        })
        .collect()
}

pub fn entry(
    name: &str,
    action: &'static str,
    args: &[&str],
) -> (String, &'static str, Vec<String>) {
    (
        format!("{name} {TITLE}"),
        action,
        args.iter().map(|&a| a.to_owned()).collect(),
    )
}

/// The `apps` route of `pkg` over `scope`, in dark mode.
pub fn bind_apps(pkg: &SkinPackage, scope: &FixtureScope) -> Bound {
    let ui = UiState::defaults(&pkg.manifest);
    let binding = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: None,
    };
    pkg.bind("apps", &binding).unwrap_or_else(|e| panic!("{e}"))
}
