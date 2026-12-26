//! The look fallbacks in the loader's report (design 26 S7): each guarded look a skin
//! sets that the app draws in its own look instead, found at load.
//!
//! The popup look needs only the skin's styles. The `setting-toggle`, the inline
//! `plan-card` and the inline `env-table` are judged where the routes place them, on the
//! page around them: each route that places one (itself or through its components) is
//! bound, in each mode the skin draws in and, per section of the route, with every
//! `section` variable set to it (its tabs) and, with two or more such variables, with the
//! first set to it and the others to the next section (so nested tabs that differ are
//! seen); a route with optional params is bound once more with them set. The stand-in
//! for the app's data is [`StandIn`], and each card is bound with a full stand-in plan and
//! a plain one (no badge, one step). A fragment borrowed from the default skin (`use
//! default`, its name possibly computed) is not judged: a load has no default skin to bind
//! it with, so a route that uses one is not judged at all. With three or more `section`
//! variables only "the first against all the others" is judged, not every pair. What a
//! route only shows with other data, or doesn't bind with this, is not judged here; the
//! app still falls back on its own data. So a clean report is no guarantee: the guard at
//! bind time decides.
//!
//! The work is bounded by the routes, their sections (seven at most) and the modes, not
//! by the skin's variables: each `ui` state is made, used and dropped in turn. Per mode a
//! route is bound with at most two states per section, plus one for its optional params;
//! each state binds the route once and once more per plan.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use gogo_contract::Value;
use gogo_contract::routes::route_spec;
use gogo_contract::settings::APP_TOGGLES;
use gogo_contract::shapes::source_shape;
use gogo_contract::sources::{SOURCES, source};

use super::{Binder, Binding, Lists, LookFallback, PlanView, UiState, run};
use crate::ast::Node;
use crate::diag::Code;
use crate::expr::{CallError, Scope};
use crate::manifest::{Mode, UiType};
use crate::package::SkinPackage;
use crate::source::Span;

/// A state of the look pass: the section shown, the section the other `section` variables
/// show (when they differ), and whether the optional route params are set.
type Variant<'a> = (Option<&'a str>, Option<&'a str>, bool);

/// One warning of the look pass, for the loader to add to its report.
#[derive(Debug, Clone)]
pub(crate) struct LookWarning {
    pub code: Code,
    pub at: Span,
    pub message: String,
    pub help: &'static str,
}

/// What the app shows in place of each look, for the warnings' help.
const OWN_LOOK: &str = "the app draws its own look for it instead; the design's S7 \
                        bounds say what a guarded look must keep to";

/// The app widgets whose look the pass judges where a route places them.
const PLACED: [&str; 3] = ["plan-card", "env-table", "setting-toggle"];

impl SkinPackage {
    /// The look fallbacks of this skin, in each mode it draws in: the popup look, then
    /// those of the routes in name order. Each fallback is said once per element, part
    /// and mode.
    pub(crate) fn look_warnings(&self) -> Vec<LookWarning> {
        self.look_pass().0
    }

    /// How many `ui` states the look pass binds routes with. Not API: a test hook, public
    /// only because the fixtures that use it are in `tests/`; it re-runs the pass.
    #[doc(hidden)]
    pub fn look_pass_states(&self) -> usize {
        self.look_pass().1
    }

    /// The warnings and the number of states the routes were bound with.
    fn look_pass(&self) -> (Vec<LookWarning>, usize) {
        let mut out = Vec::new();
        let mut states = 0;
        let mut seen = HashSet::new();
        let section_vars = self
            .manifest
            .ui
            .iter()
            .filter(|v| v.ty == UiType::Section)
            .count();
        let routes: Vec<&str> = self
            .routes
            .values()
            .filter(|r| self.places_guarded(&r.children, &mut BTreeSet::new()))
            .map(|r| r.name.as_str())
            .collect();
        for mode in &self.manifest.modes {
            out.extend(self.popup_warning(*mode));
            for route in &routes {
                let spec = route_spec(route);
                let sections = spec.map(|r| r.sections).unwrap_or_default();
                let optional = spec
                    .is_some_and(|r| r.params.iter().any(|p| p.optional && p.name != "section"));
                // Each state is made, used and dropped in turn: one at a time. Per
                // section: all `section` variables showing it, then (with two or more)
                // the first showing it and the others the next one, so a layout that
                // needs two to differ is judged. Then once with the optional params set.
                let mut variants: Vec<Variant<'_>> = Vec::new();
                if sections.is_empty() || section_vars == 0 {
                    variants.push((None, None, false));
                } else {
                    for (i, s) in sections.iter().enumerate() {
                        variants.push((Some(*s), None, false));
                        if section_vars > 1 && sections.len() > 1 {
                            let next = sections[(i + 1) % sections.len()];
                            variants.push((Some(*s), Some(next), false));
                        }
                    }
                }
                if optional {
                    let first = sections.first().copied().filter(|_| section_vars > 0);
                    variants.push((first, None, true));
                }
                for (section, other, with_optional) in variants {
                    let ui = match (section, other) {
                        (Some(s), Some(o)) => UiState::showing_mixed(&self.manifest, s, o),
                        (Some(s), None) => UiState::showing(&self.manifest, s),
                        _ => UiState::defaults(&self.manifest),
                    };
                    states += 1;
                    let scope = StandIn::new(route, section, with_optional);
                    let binding = Binding {
                        scope: &scope,
                        ui: &ui,
                        mode: *mode,
                        default: None,
                    };
                    for f in self.route_fallbacks(route, &binding) {
                        if seen.insert((f.at, f.widget, f.part, *mode)) {
                            out.push(warning(&f, *mode));
                        }
                    }
                }
            }
        }
        (out, states)
    }

    /// Whether `nodes` place a guarded widget, themselves or in a component they use.
    /// `entered`: the components already looked into, so each is read once.
    fn places_guarded<'a>(&'a self, nodes: &'a [Node], entered: &mut BTreeSet<&'a str>) -> bool {
        nodes.iter().any(|n| {
            if PLACED.contains(&n.name.as_str()) {
                return true;
            }
            // `use "name"`; a fragment borrowed from the default skin is not followed:
            // a load has no default skin to bind it with.
            let used = match (n.name.as_str(), n.args.as_slice()) {
                ("use", [a]) => a
                    .val
                    .plain()
                    .and_then(|name| self.components.get_key_value(name)),
                _ => None,
            };
            if let Some((name, c)) = used
                && entered.insert(name.as_str())
                && self.places_guarded(&c.body, entered)
            {
                return true;
            }
            self.places_guarded(&n.children, entered)
        })
    }

    /// Why the skin's popup look is not used in `mode`, if it isn't: the style that fails
    /// and the check, or the error that kept it from being judged.
    fn popup_warning(&self, mode: Mode) -> Option<LookWarning> {
        let popup = self.styles.get("popup")?.span;
        let ui = UiState::defaults(&self.manifest);
        let scope = StandIn::new("popup", None, false);
        let binding = Binding {
            scope: &scope,
            ui: &ui,
            mode,
            default: None,
        };
        let overrides = BTreeSet::new();
        let judged =
            Binder::new(self, &binding, &overrides, false, "popup").and_then(|b| b.popup_look_of());
        let (at, what) = match judged {
            Ok(Ok(_) | Err(None)) => return None,
            // A style the skin left out is derived from the others: point at `popup`.
            Ok(Err(Some((style, why)))) => (
                self.styles.get(style).map_or(popup, |s| s.span),
                format!("`{style}`, {} mode: {why}", mode.name()),
            ),
            Err(e) => (popup, format!("popup styles, {} mode: {e}", mode.name())),
        };
        Some(LookWarning {
            code: Code::PopupLookFallback,
            at,
            message: format!("{what}; the app's own popup look is drawn"),
            help: OWN_LOOK,
        })
    }

    /// The look fallbacks of `route` bound with the stand-in data: bound again with a
    /// stand-in plan for each card the first binding placed, as a card with no plan is
    /// left empty.
    fn route_fallbacks(&self, route: &str, binding: &Binding<'_>) -> Vec<LookFallback> {
        let overrides = BTreeSet::new();
        let Ok(bound) = run(self, route, binding, &overrides, false, None, false) else {
            return Vec::new();
        };
        let mut out = bound.look_fallbacks;
        // Each plan a card can come as: with every part, and with the fewest.
        if !bound.plans.is_empty() {
            for plan in [stand_in_plan as fn() -> PlanView, plain_plan] {
                let lists = Lists {
                    height: 100_000.0,
                    plans: bound
                        .plans
                        .iter()
                        .map(|p| (p.key.clone(), plan()))
                        .collect(),
                    ..Lists::default()
                };
                if let Ok(bound) = run(self, route, binding, &overrides, false, Some(&lists), false)
                {
                    out.extend(bound.look_fallbacks);
                }
            }
        }
        out
    }
}

fn warning(f: &LookFallback, mode: Mode) -> LookWarning {
    let (code, what) = match f.widget {
        "plan-card" => (Code::PlanCardLookFallback, "plan-card"),
        "setting-toggle" => (Code::ToggleLookFallback, "setting-toggle"),
        _ => (Code::EnvTableLookFallback, "env-table"),
    };
    LookWarning {
        code,
        at: f.at,
        message: format!(
            "`{what}.{}`, {} mode: {}; the app's own look is drawn",
            f.part,
            mode.name(),
            f.why
        ),
        help: OWN_LOOK,
    }
}

/// A plan with every part a card has: a badge, steps, totals and a warning.
fn stand_in_plan() -> PlanView {
    PlanView {
        title: "Example plan".to_owned(),
        verb: "Uninstall".to_owned(),
        badge: Some("Destructive".to_owned()),
        steps: vec![
            "First step".to_owned(),
            "Second step".to_owned(),
            "Third step".to_owned(),
        ],
        totals: Some("1 GB".to_owned()),
        warnings: vec!["A warning".to_owned()],
        reversible: false,
        destructive: true,
        subject: "Example".to_owned(),
        changed: false,
        serial: 0,
    }
}

/// A plan with the fewest parts: no badge, one step, no totals or warnings, reversible.
fn plain_plan() -> PlanView {
    PlanView {
        title: "Example plan".to_owned(),
        verb: String::new(),
        badge: None,
        steps: vec!["Only step".to_owned()],
        totals: None,
        warnings: Vec::new(),
        reversible: true,
        destructive: false,
        subject: String::new(),
        changed: false,
        serial: 1,
    }
}

/// The `settings` source with a row for every switch the app may draw, on every system,
/// so each placed `setting-toggle` is judged and a skin loads alike everywhere.
fn stand_in_settings() -> Value {
    let row = source_shape("settings").and_then(|list| list.item());
    let rows = APP_TOGGLES.iter().filter_map(|t| {
        let Value::Map(mut row) = row?.blank() else {
            return None;
        };
        row.insert("key".to_owned(), Value::str(t.key));
        row.insert("value".to_owned(), Value::Bool(false));
        Some(Value::Map(row))
    });
    Value::List(rows.collect())
}

/// The app's data as a load-time check sees it: every source blank (an empty list, empty
/// text, zero, the first word of a choice) on `route`, a game id for its `id`, the
/// section shown for its `section`, and
/// an env list of one secret and one plain variable, so env tables show their rows.
struct StandIn {
    vars: BTreeMap<&'static str, Value>,
    params: BTreeMap<&'static str, Value>,
}

impl StandIn {
    fn new(route: &str, section: Option<&str>, optionals: bool) -> Self {
        let mut vars: BTreeMap<&'static str, Value> = SOURCES
            .iter()
            .filter(|s| s.params.is_empty())
            .filter_map(|s| Some((s.name, source_shape(s.name)?.blank())))
            .collect();
        vars.insert("settings", stand_in_settings());
        if let Some(Value::Map(m)) = vars.get_mut("route") {
            m.insert("current".to_owned(), Value::str(route));
        }
        let params = route_spec(route)
            .map(|r| r.params)
            .unwrap_or_default()
            .iter()
            .filter_map(|p| match p.name {
                "section" => Some((p.name, Value::str(section?))),
                // A game's id; an optional one is set only in the variant that has them.
                _ if !p.optional || optionals => Some((p.name, Value::str("1"))),
                _ => None,
            })
            .collect();
        StandIn { vars, params }
    }
}

impl Scope for StandIn {
    fn var(&self, name: &str) -> Option<&Value> {
        self.vars.get(name)
    }

    fn param(&self, name: &str) -> Option<&Value> {
        self.params.get(name)
    }

    fn token(&self, _: &str) -> Option<&Value> {
        None
    }

    fn call(&self, name: &str, _: &[&Value]) -> Option<Result<Value, CallError>> {
        source(name)?;
        if name == "game.env" {
            let row = |name: &str, value: Value| {
                Value::Map(BTreeMap::from([
                    ("name".to_owned(), Value::str(name)),
                    ("value".to_owned(), value),
                    ("source".to_owned(), Value::str("override")),
                    ("beats".to_owned(), Value::List(Vec::new())),
                    ("locked".to_owned(), Value::Bool(false)),
                    ("own".to_owned(), Value::Bool(true)),
                    ("stray".to_owned(), Value::Bool(false)),
                    ("stored".to_owned(), Value::str("")),
                ]))
            };
            return Some(Ok(Value::List(vec![
                row("EXAMPLE_TOKEN", Value::Masked),
                row("EXAMPLE_FLAG", Value::str("1")),
            ])));
        }
        if name == "settings" {
            return Some(Ok(stand_in_settings()));
        }
        Some(Ok(source_shape(name)?.blank()))
    }

    fn now(&self) -> f64 {
        0.0
    }
}
