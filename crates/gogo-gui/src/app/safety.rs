//! Every safety screen, over the fake engine, driven as the shell drives the app. Time is
//! given by hand: a press counts only once its screen has been up for the dwell.

use std::sync::{Arc, Mutex};

use gogo_contract::{PlanFacts, Value, actions};
use gogo_gui_model::fake::FakePlan;
use gogo_gui_model::{
    ConflictFile, ErrorView, GuiFlag, Invocation, JobId, Modal, Plan, PlanStep, PromptAnswer,
    PromptReply, PromptSpec, Side, StepKind, Wording,
};
use gogo_ui_interact::{ImeInput, Key, LayerKind, Modifiers, PointerButton};
use gogo_ui_ir::Paint;
use gogo_ui_shell::accesskit::{Action, ActionData, ActionRequest, Live, Role, Toggled, TreeId};

use gogo_skin::Mode;

use super::choosing::{installed, light};
use super::tests::{SIZE, app, at, bounds, click_at};
use super::*;
use crate::desktop::{Desktop, Preference};
use crate::dialog;

/// The smallest window the app asks for.
const SMALL: (f32, f32) = (640.0, 400.0);

type Heard = Arc<Mutex<Vec<Option<PromptAnswer>>>>;

const WORDING: Wording = Wording {
    title: "A test value",
    yes: "Answer",
};

/// A frame built for `size` and presented at `ms`, until nothing more is asked for.
fn see_at(app: &mut App, size: (f32, f32), ms: u64) {
    app.draw(size);
    if app.show(at(ms)) {
        app.draw(size);
        app.show(at(ms));
    }
}

fn see(app: &mut App, ms: u64) {
    see_at(app, SIZE, ms);
}

fn move_to(app: &mut App, (x, y): (f64, f64), ms: u64) {
    app.input(Input::PointerMoved { x, y }, at(ms));
}

fn down(app: &mut App, (x, y): (f64, f64), ms: u64) {
    let button = PointerButton::Primary;
    move_to(app, (x, y), ms);
    app.input(Input::PointerDown { button, x, y }, at(ms));
}

fn up(app: &mut App, (x, y): (f64, f64), ms: u64) {
    let button = PointerButton::Primary;
    app.input(Input::PointerUp { button, x, y }, at(ms));
}

/// A click on the button called `label`, then a frame.
fn click(app: &mut App, label: &str, ms: u64) {
    let point = bounds(app, Role::Button, label);
    down(app, point, ms);
    up(app, point, ms + 1);
    see(app, ms + 2);
}

fn key_down(app: &mut App, key: Key, ms: u64) {
    let input = Input::KeyDown {
        key,
        mods: Modifiers::default(),
        repeat: false,
    };
    app.input(input, at(ms));
}

fn tap(app: &mut App, key: Key, ms: u64) {
    key_down(app, key, ms);
    app.input(Input::KeyUp { key }, at(ms + 1));
    see(app, ms + 2);
}

fn escape(app: &mut App, ms: u64) {
    tap(app, Key::Escape, ms);
}

/// A screen reader asks for `action` on the node with `role` and `label`, then a frame.
fn assist(
    app: &mut App,
    role: Role,
    label: &str,
    action: Action,
    data: Option<ActionData>,
    ms: u64,
) {
    let tree = app.accessibility_tree();
    let (id, _) = tree
        .nodes
        .iter()
        .find(|(_, n)| n.role() == role && n.label() == Some(label))
        .unwrap_or_else(|| panic!("no {role:?} called {label}: {:?}", read(app)));
    let request = ActionRequest {
        action,
        target_tree: TreeId::ROOT,
        target_node: *id,
        data,
    };
    app.accessibility_action(request, at(ms));
    see(app, ms + 1);
}

/// Everything assistive technology is told.
fn read(app: &mut App) -> Vec<String> {
    app.accessibility_tree()
        .nodes
        .iter()
        .flat_map(|(_, n)| [n.label(), n.value()])
        .flatten()
        .map(str::to_owned)
        .collect()
}

fn heard(app: &mut App, text: &str) -> bool {
    read(app).iter().any(|line| line.contains(text))
}

fn has_role(app: &mut App, role: Role) -> bool {
    app.accessibility_tree()
        .nodes
        .iter()
        .any(|(_, n)| n.role() == role)
}

fn disabled(app: &mut App, label: &str) -> bool {
    app.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::Button && n.label() == Some(label))
        .unwrap_or_else(|| panic!("no button {label}"))
        .1
        .is_disabled()
}

fn focused(app: &mut App) -> Option<String> {
    app.interaction.focus().map(|t| t.key.clone())
}

fn screen(app: &App) -> &'static str {
    match app.data.modal() {
        None => "none",
        Some(Modal::Prompt { .. }) => "prompt",
        Some(Modal::Planning { .. }) => "planning",
        Some(Modal::PlanCard { .. }) => "card",
        Some(Modal::Strong { .. }) => "strong",
        Some(Modal::Error { .. }) => "error",
    }
}

fn runs(app: &mut App) -> usize {
    app.data.backend().runs.len()
}

/// A skin's control invokes `name` for a game, from a real press that lands on nothing,
/// and the frame after it is presented at `ms`.
fn start(app: &mut App, name: &str, extra: &[(&str, Value)], ms: u64) {
    let nowhere = (-10.0, -10.0);
    down(app, nowhere, ms);
    up(app, nowhere, ms);
    let spec = actions::action(name).expect(name);
    let mut invocation = Invocation::new(spec);
    for param in spec.params {
        if let Some((_, value)) = extra.iter().find(|(n, _)| *n == param.name) {
            invocation = invocation.arg(param.name, value.clone());
        } else if !param.optional {
            let value = match param.ty {
                actions::ParamType::Bool => Value::Bool(false),
                actions::ParamType::Index | actions::ParamType::Indices => Value::Num(1.0),
                _ => Value::str("1"),
            };
            invocation = invocation.arg(param.name, value);
        }
    }
    let event = act::number(app.interaction.latest());
    app.invoke(&invocation, event);
    see(app, ms);
}

fn script(app: &mut App, action: &'static str, plan: FakePlan) {
    app.data.backend_mut().set_plan(action, plan);
}

/// A destructive plan about "Example Game".
fn destructive(verb: &str) -> FakePlan {
    let mut plan = FakePlan::with(PlanFacts {
        removes_dlc: true,
        purge_state: true,
        ..PlanFacts::changes()
    });
    plan.plan.verb = verb.to_owned();
    plan.plan.title = format!("{verb} it?");
    plan.plan.reversible = false;
    plan
}

/// A running job asks `spec`; returns where its answers go.
fn job_asks(app: &mut App, spec: PromptSpec) -> Heard {
    start(app, "game.verify", &[], 10);
    assert_eq!(runs(app), 1);
    let answers = Heard::default();
    let sink = Arc::clone(&answers);
    app.data.backend().sink(0).ask(
        spec,
        PromptReply::new(move |answer| sink.lock().expect("not poisoned").push(answer)),
    );
    answers
}

fn answers(heard: &Heard) -> Vec<Option<PromptAnswer>> {
    heard.lock().expect("not poisoned").clone()
}

fn confirm_question() -> PromptSpec {
    PromptSpec::Confirm {
        label: "Replace the files?".to_owned(),
    }
}

#[test]
fn a_jobs_question_is_shown_and_answered_and_nothing_is_cancelled_unseen() {
    let mut app = app();
    let answered = job_asks(&mut app, confirm_question());
    // The wake alone asks for a frame: no source changed.
    assert!(app.wake());
    see(&mut app, 1000);
    assert!(heard(&mut app, "Replace the files?"));
    assert!(has_role(&mut app, Role::Dialog));
    assert!(!heard(&mut app, "Verify files"), "the page is not exposed");
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CANCEL));
    assert!(answers(&answered).is_empty());
    click(&mut app, "Yes", 1100);
    assert!(answers(&answered).is_empty(), "too soon");
    click(&mut app, "Yes", 1600);
    assert_eq!(answers(&answered), [Some(PromptAnswer::Yes)]);
    assert_eq!(screen(&app), "none");
}

#[test]
fn no_answers_no_and_cancel_answers_nothing() {
    for (button, expected) in [("No", Some(PromptAnswer::No)), ("Cancel", None)] {
        let mut app = app();
        let answered = job_asks(&mut app, confirm_question());
        app.wake();
        see(&mut app, 1000);
        click(&mut app, button, 1600);
        assert_eq!(answers(&answered), [expected], "{button}");
    }
}

#[test]
fn a_choice_a_text_and_a_secret_are_answered() {
    let mut app = app();
    let answered = job_asks(
        &mut app,
        PromptSpec::Choice {
            label: "Which build?".to_owned(),
            options: vec!["1.4".to_owned(), "1.5".to_owned()],
        },
    );
    app.wake();
    see(&mut app, 1000);
    click(&mut app, "1.5", 1600);
    assert_eq!(answers(&answered), [Some(PromptAnswer::Choice(1))]);

    let mut app = app_with_text_prompt();
    see(&mut app.0, 1000);
    assert!(heard(&mut app.0, "before"));
    assert_eq!(focused(&mut app.0).as_deref(), Some(dialog::CANCEL));
    click_field(&mut app.0, "Name", 1100);
    tap(&mut app.0, Key::Backspace, 1110);
    app.0.input(Input::Text(" Ünd".to_owned()), at(1120));
    see(&mut app.0, 1121);
    // Enter in the field does nothing.
    tap(&mut app.0, Key::Enter, 1600);
    assert!(answers(&app.1).is_empty());
    click(&mut app.0, "Answer", 1700);
    assert_eq!(
        answers(&app.1),
        [Some(PromptAnswer::Text("befor Ünd".to_owned()))]
    );

    let mut app = super::tests::app();
    let answered = job_asks(
        &mut app,
        PromptSpec::Secret {
            wording: WORDING,
            label: "The key".to_owned(),
        },
    );
    app.wake();
    see(&mut app, 1000);
    assert!(!heard(&mut app, "Sign in"), "not the sign-in dialog");
    click(&mut app, "Paste", 1600);
    assert!(app.wants_paste());
    app.pasted(Some(Zeroizing::new("sesame".to_owned())));
    see(&mut app, 1610);
    assert!(!heard(&mut app, "sesame"));
    assert!(!app.dump().contains("sesame"));
    click(&mut app, "Answer", 1700);
    assert_eq!(
        answers(&answered),
        [Some(PromptAnswer::Secret(gogo_gui_model::Secret::new(
            "sesame"
        )))]
    );
}

fn app_with_text_prompt() -> (App, Heard) {
    let mut app = app();
    let answered = job_asks(
        &mut app,
        PromptSpec::Text {
            wording: WORDING,
            label: "Name".to_owned(),
            default: "before".to_owned(),
        },
    );
    app.wake();
    (app, answered)
}

fn click_field(app: &mut App, name: &str, ms: u64) {
    let point = bounds(app, Role::TextInput, name);
    down(app, point, ms);
    up(app, point, ms + 1);
    see(app, ms + 2);
}

#[test]
fn conflicts_apply_only_once_every_file_is_decided() {
    let mut app = app();
    use Side::{Both, Cloud, Local, Skip};
    let file = |name: &str| ConflictFile {
        id: format!("saves/{name}"),
        name: name.to_owned(),
        local: "yesterday".to_owned(),
        cloud: "today".to_owned(),
        choices: vec![Cloud, Local, Both, Skip],
    };
    let answered = job_asks(
        &mut app,
        PromptSpec::Conflicts {
            files: vec![file("a.sav"), file("b.sav")],
        },
    );
    app.wake();
    see(&mut app, 1000);
    assert!(disabled(&mut app, "Apply"));
    assert!(heard(&mut app, "Choose for 2 more saves to apply."));
    // Nothing is picked in advance, and Cancel has the keyboard.
    let tree = app.accessibility_tree();
    assert!(
        !tree
            .nodes
            .iter()
            .any(|(_, n)| n.toggled() == Some(Toggled::True))
    );
    assert_eq!(focused(&mut app).as_deref(), Some("dialog/cancel"));
    let places = |app: &mut App| {
        [
            "Keep this computer's a.sav",
            "Skip a.sav",
            "Skip b.sav",
            "Cancel",
        ]
        .map(|name| bounds(app, Role::Button, name))
    };
    let before = places(&mut app);
    click(&mut app, "Keep this computer's a.sav", 1600);
    assert_eq!(places(&mut app), before, "picking moves nothing");
    assert!(disabled(&mut app, "Apply"));
    assert!(heard(&mut app, "Choose for 1 more save to apply."));
    // The picked side is filled, and ticked, unlike the others of its file.
    let drawn = app.shown.dialog.clone().expect("a dialog");
    let tree = drawn.tree();
    let fill = |key: &str| {
        tree.get(tree.by_key(key).expect(key))
            .expect(key)
            .paint
            .fill
            .clone()
    };
    let chosen = [crate::colors::DARK.chosen, crate::colors::LIGHT.chosen];
    let filled = |key: &str| chosen.iter().any(|c| Paint::solid(*c).fill == fill(key));
    assert!(filled("dialog/local/0"));
    assert!(!filled("dialog/cloud/0") && !filled("dialog/local/1"));
    assert!(tree.by_key("dialog/local/0/tick").is_some());
    assert!(tree.by_key("dialog/cloud/0/tick").is_none());
    click(&mut app, "Keep the cloud's b.sav", 1700);
    assert!(heard(&mut app, "Every save has a choice."));
    let tree = app.accessibility_tree();
    let picked = tree
        .nodes
        .iter()
        .filter(|(_, n)| n.toggled() == Some(Toggled::True))
        .count();
    assert_eq!(picked, 2);
    click(&mut app, "Apply", 1800);
    assert_eq!(
        answers(&answered),
        [Some(PromptAnswer::Sides(vec![
            ("saves/a.sav".to_owned(), Local),
            ("saves/b.sav".to_owned(), Cloud),
        ]))]
    );
}

#[test]
fn one_press_picks_a_side_for_every_file_that_offers_it() {
    use Side::{Local, Skip};
    let mut app = app();
    // A push offers no cloud side: there is no "all cloud" to press.
    let file = |name: &str, choices: Vec<Side>| ConflictFile {
        id: name.to_owned(),
        name: name.to_owned(),
        local: "yesterday".to_owned(),
        cloud: "today".to_owned(),
        choices,
    };
    let answered = job_asks(
        &mut app,
        PromptSpec::Conflicts {
            files: vec![file("a.sav", vec![Local, Skip]), file("b.sav", vec![Skip])],
        },
    );
    app.wake();
    see(&mut app, 1000);
    let names: Vec<String> = app
        .accessibility_tree()
        .nodes
        .iter()
        .filter_map(|(_, n)| n.label().map(str::to_owned))
        .collect();
    assert!(
        !names.iter().any(|n| n.contains("keep the cloud's")),
        "{names:?}"
    );
    click(&mut app, "All: keep this computer's", 1600);
    assert!(disabled(&mut app, "Apply"), "b.sav has no such side");
    click(&mut app, "Skip b.sav", 1700);
    click(&mut app, "Apply", 1800);
    assert_eq!(
        answers(&answered),
        [Some(PromptAnswer::Sides(vec![
            ("a.sav".to_owned(), Local),
            ("b.sav".to_owned(), Skip),
        ]))]
    );
}

#[test]
fn a_plan_card_confirms_after_the_dwell_with_a_fresh_press() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    assert_eq!(screen(&app), "card");
    assert!(has_role(&mut app, Role::Dialog));
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    assert!(!heard(&mut app, "Verify files"), "the page is not exposed");
    // It starts on nothing, so that Enter confirms.
    assert_eq!(focused(&mut app), None);
    click(&mut app, "Do", 1100);
    assert_eq!(runs(&mut app), 0, "too soon");
    tap(&mut app, Key::Tab, 1110);
    tap(&mut app, Key::Tab, 1120);
    assert_eq!(screen(&app), "card");
    click(&mut app, "Do", 1600);
    assert_eq!(runs(&mut app), 1);
    assert_eq!(screen(&app), "none");
}

#[test]
fn enter_confirms_a_plan_card_with_nothing_focused() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    // Down before the dwell, repeating after it: neither counts.
    key_down(&mut app, Key::Enter, 1100);
    app.input(
        Input::KeyDown {
            key: Key::Enter,
            mods: Modifiers::default(),
            repeat: true,
        },
        at(1700),
    );
    app.input(Input::KeyUp { key: Key::Enter }, at(1701));
    see(&mut app, 1702);
    assert_eq!(runs(&mut app), 0);
    tap(&mut app, Key::Enter, 1800);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_changed_plan_shows_the_card_again() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    let first = app.data.modal_ticket();
    script(
        &mut app,
        "game.update",
        FakePlan {
            inputs: 1,
            ..FakePlan::default()
        },
    );
    click(&mut app, "Do", 1600);
    assert_eq!(runs(&mut app), 0);
    assert_eq!(screen(&app), "card");
    assert_ne!(app.data.modal_ticket(), first);
    assert!(heard(&mut app, "The plan changed."));
    click(&mut app, "Do", 1700);
    assert_eq!(runs(&mut app), 0, "the new card has its own dwell");
    click(&mut app, "Do", 2300);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_typed_confirmation_needs_the_exact_title() {
    let mut app = app();
    script(&mut app, "game.remove", destructive("Remove"));
    start(&mut app, "game.remove", &[], 1000);
    assert_eq!(screen(&app), "card");
    click(&mut app, "Remove", 1600);
    assert_eq!(screen(&app), "strong");
    assert!(has_role(&mut app, Role::AlertDialog));
    assert!(!heard(&mut app, "Verify files"));
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CANCEL));
    assert!(disabled(&mut app, "Remove"));
    let field = "Type the title: Example Game";
    click_field(&mut app, field, 1700);
    for (typed, ms) in [("example", 1710), (" game", 1720)] {
        app.input(Input::Text(typed.to_owned()), at(ms));
        see(&mut app, ms + 1);
    }
    assert!(disabled(&mut app, "Remove"), "the case counts");
    for _ in 0.."example game".len() {
        tap(&mut app, Key::Backspace, 1730);
    }
    app.input(Input::Text("Example Game".to_owned()), at(1800));
    see(&mut app, 1801);
    assert!(!disabled(&mut app, "Remove"));
    assert_eq!(runs(&mut app), 0, "typing answers nothing");
    click(&mut app, "Remove", 2400);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn the_title_can_be_pasted_or_set_by_assistive_technology() {
    let field = "Type the title: Example Game";
    for paste in [true, false] {
        let mut app = app();
        script(&mut app, "game.remove", destructive("Remove"));
        start(&mut app, "game.remove", &[], 1000);
        click(&mut app, "Remove", 1600);
        if paste {
            click_field(&mut app, field, 2300);
            let mods = Modifiers {
                ctrl: cfg!(not(target_os = "macos")),
                meta: cfg!(target_os = "macos"),
                ..Modifiers::default()
            };
            app.input(
                Input::KeyDown {
                    key: Key::Char('v'),
                    mods,
                    repeat: false,
                },
                at(2310),
            );
            assert!(app.wants_paste());
            app.pasted(Some(Zeroizing::new("Example Game\nand more".to_owned())));
            see(&mut app, 2320);
        } else {
            let value = ActionData::Value("Example Game".into());
            assist(
                &mut app,
                Role::TextInput,
                field,
                Action::SetValue,
                Some(value),
                2300,
            );
        }
        assert_eq!(runs(&mut app), 0, "neither is a press");
        click(&mut app, "Remove", 2900);
        assert_eq!(runs(&mut app), 1, "paste: {paste}");
    }
}

/// A destructive confirmation that takes a hold, presented at 1600.
pub(super) fn hold_screen() -> App {
    let mut app = app();
    script(&mut app, "account.sign_out", destructive("Sign out"));
    start(
        &mut app,
        "account.sign_out",
        &[("purge_state", Value::Bool(true))],
        1000,
    );
    click(&mut app, "Sign out", 1600);
    assert_eq!(screen(&app), "strong");
    app
}

pub(super) const HOLD_LABEL: &str = "Hold to Sign out";

/// Frames from `from` to `to`, as the app asks for them while a hold is down.
fn frames(app: &mut App, from: u64, to: u64) {
    for ms in (from..=to).step_by(50) {
        see(app, ms);
    }
}

#[test]
fn a_hold_confirms_only_when_held_for_a_second() {
    let mut app = hold_screen();
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CANCEL));
    let button = bounds(&mut app, Role::Button, HOLD_LABEL);
    down(&mut app, button, 2300);
    frames(&mut app, 2300, 2800);
    up(&mut app, button, 2810);
    frames(&mut app, 2850, 4000);
    assert_eq!(runs(&mut app), 0, "let go");

    down(&mut app, button, 4100);
    frames(&mut app, 4100, 5000);
    assert_eq!(runs(&mut app), 0, "not yet");
    frames(&mut app, 5050, 5250);
    assert_eq!(runs(&mut app), 1);
    assert_eq!(screen(&app), "none");
}

#[test]
fn a_running_hold_fills_a_track_that_stays_where_it_is() {
    for size in [SIZE, SMALL] {
        let mut app = hold_screen();
        see_at(&mut app, size, 2000);
        let rect = |app: &App, key: &str| {
            let dialog = app.shown.dialog.as_ref().expect("the dialog");
            dialog.rect(key).expect(key)
        };
        let track = rect(&app, "dialog/track");
        let button = bounds(&mut app, Role::Button, HOLD_LABEL);
        assert_eq!(rect(&app, "dialog/done").width(), 0.0);
        // Past the dwell the smaller window starts over.
        down(&mut app, button, 2600);
        let mut filled = Vec::new();
        see_at(&mut app, size, 2650);
        for ms in [2800, 3000, 3200, 3400] {
            see_at(&mut app, size, ms);
            let done = rect(&app, "dialog/done");
            assert_eq!(rect(&app, "dialog/track"), track, "at {ms}");
            // Inside the track's edge.
            assert!(done.x0 > track.x0 && done.x1 < track.x1, "{done:?}");
            assert!(done.y0 > track.y0 && done.y1 < track.y1, "{done:?}");
            filled.push(done.width());
        }
        assert!(filled.windows(2).all(|w| w[0] < w[1]), "{filled:?}");
        assert_eq!(runs(&mut app), 0);
    }
}

#[test]
fn a_release_during_a_stalled_frame_is_heard_before_the_hold_completes() {
    let mut app = hold_screen();
    let button = bounds(&mut app, Role::Button, HOLD_LABEL);
    down(&mut app, button, 2300);
    see(&mut app, 2310);
    // The next frame takes two seconds, and the release comes after it.
    app.draw(SIZE);
    app.show(at(4400));
    up(&mut app, button, 4401);
    frames(&mut app, 4450, 5000);
    assert_eq!(runs(&mut app), 0);
}

#[test]
fn a_screen_reader_holds_in_two_steps() {
    let mut app = hold_screen();
    assist(
        &mut app,
        Role::Button,
        HOLD_LABEL,
        Action::Click,
        None,
        2300,
    );
    assert!(heard(&mut app, "Activate again to start holding."));
    frames(&mut app, 2350, 3600);
    assert_eq!(runs(&mut app), 0, "once only arms");
    assist(
        &mut app,
        Role::Button,
        HOLD_LABEL,
        Action::Click,
        None,
        3700,
    );
    assert!(heard(&mut app, "Holding"));
    frames(&mut app, 3750, 4900);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn trap_1_a_hold_whose_control_moves_never_completes() {
    let mut app = hold_screen();
    let button = bounds(&mut app, Role::Button, HOLD_LABEL);
    down(&mut app, button, 2300);
    see(&mut app, 2310);
    assert!(app.holding.is_some());
    // The window shrinks: the button is no longer under the pointer. No input says so.
    see_at(&mut app, (900.0, 600.0), 2400);
    assert!(app.holding.is_none());
    for ms in (2450..=4000).step_by(50) {
        see_at(&mut app, (900.0, 600.0), ms);
    }
    assert_eq!(runs(&mut app), 0);
    assert_eq!(screen(&app), "strong");
}

#[test]
fn trap_2_esc_on_the_old_frame_cancels_nothing_unseen() {
    let mut app = app();
    let answered = job_asks(&mut app, confirm_question());
    assert!(app.wake());
    // The dialog is not on the display yet.
    let esc = Input::KeyDown {
        key: Key::Escape,
        mods: Modifiers::default(),
        repeat: false,
    };
    app.input(esc, at(900));
    app.input(Input::KeyUp { key: Key::Escape }, at(901));
    assert_eq!(screen(&app), "prompt");
    // Built but not presented: still not on the display.
    app.draw(SIZE);
    escape_without_a_frame(&mut app, 910);
    assert_eq!(screen(&app), "prompt");
    assert!(answers(&answered).is_empty());
    see(&mut app, 1000);
    escape(&mut app, 1001);
    assert_eq!(answers(&answered), [None]);
}

fn escape_without_a_frame(app: &mut App, ms: u64) {
    key_down(app, Key::Escape, ms);
    app.input(Input::KeyUp { key: Key::Escape }, at(ms + 1));
}

#[test]
fn trap_3_a_dialog_that_cannot_be_built_is_not_cancelled_unseen() {
    let mut app = app();
    app.break_dialogs = true;
    let answered = job_asks(&mut app, confirm_question());
    app.wake();
    see(&mut app, 1000);
    see(&mut app, 2000);
    assert_eq!(screen(&app), "prompt");
    assert!(answers(&answered).is_empty());
    assert!(app.since.is_none(), "the model was not told it was shown");
    assert!(heard(&mut app, "A question could not be shown"));
    assert!(!heard(&mut app, "Verify files"));
    tap(&mut app, Key::Enter, 2100);
    assert!(answers(&answered).is_empty());
    escape(&mut app, 2200);
    assert_eq!(answers(&answered), [None]);
}

#[test]
fn a_destructive_plan_that_can_be_undone_says_so_gravely_on_both_its_screens() {
    let mut app = app();
    let mut plan = destructive("Replace");
    plan.plan.reversible = true;
    script(&mut app, "game.update", plan);
    start(&mut app, "game.update", &[], 1000);
    assert_eq!(screen(&app), "card");
    assert!(heard(&mut app, "This replaces data. It can be undone."));
    assert!(!heard(&mut app, "This can be undone."));
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    click(&mut app, "Replace", 1600);
    assert_eq!(screen(&app), "strong");
    assert!(heard(&mut app, "This replaces data. It can be undone."));
    // The hold or the typed title says how to confirm instead.
    assert!(!heard(&mut app, "Nothing changes until you confirm."));
    assert_eq!(runs(&mut app), 0);
}

fn long_plan(warnings: usize) -> FakePlan {
    FakePlan {
        plan: Plan {
            verb: "Verify".to_owned(),
            title: "Replace 60 files?".to_owned(),
            subject: "Example Game".to_owned(),
            steps: (0..60)
                .map(|i| PlanStep {
                    kind: StepKind::Replace,
                    text: format!("file-{i:02}.bin"),
                    bytes: Some(1_000_000),
                })
                .collect(),
            download: Some(60_000_000),
            warnings: (0..warnings).map(|i| format!("warning {i}")).collect(),
            reversible: true,
            ..Plan::default()
        },
        ..FakePlan::default()
    }
}

fn inside(app: &mut App, label: &str) {
    let (x, y) = bounds(app, Role::Button, label);
    assert!(x > 0.0 && x < f64::from(SMALL.0), "{label} at {x}");
    assert!(y > 0.0 && y < f64::from(SMALL.1), "{label} at {y}");
}

#[test]
fn trap_4_a_long_plan_is_paged_with_its_warnings_and_buttons_on_every_page() {
    let mut app = app();
    script(&mut app, "game.update", long_plan(1));
    start(&mut app, "game.update", &[], 1000);
    see_at(&mut app, SMALL, 1000);
    let mut seen = Vec::new();
    for page in 0..60 {
        inside(&mut app, "Cancel");
        inside(&mut app, "Verify");
        assert!(heard(&mut app, "Warning: warning 0"), "page {page}");
        assert!(heard(&mut app, "To download: 60.0 MB"), "page {page}");
        assert!(heard(&mut app, "Nothing changes until you confirm."));
        seen.extend(read(&mut app).into_iter().filter(|l| l.contains(".bin")));
        if disabled(&mut app, "Next") {
            break;
        }
        let next = bounds(&mut app, Role::Button, "Next");
        down(&mut app, next, 1010 + page);
        up(&mut app, next, 1010 + page);
        see_at(&mut app, SMALL, 1010 + page);
    }
    for i in 0..60 {
        let file = format!("file-{i:02}.bin");
        assert!(seen.iter().any(|l| l.contains(&file)), "{file} never shown");
    }
}

#[test]
fn trap_4_what_cannot_fit_cannot_be_confirmed() {
    let mut small = super::tests::app();
    script(&mut small, "game.update", long_plan(12));
    start_small(&mut small);
    assert!(heard(&mut small, "Make the window larger"));
    assert!(disabled(&mut small, "Verify"));
    assert!(!heard(&mut small, "file-00.bin"));
    assert!(small.since.is_none(), "the model was not told it was shown");
    key_down(&mut small, Key::Enter, 3000);
    small.input(Input::KeyUp { key: Key::Enter }, at(3001));
    see_at(&mut small, SMALL, 3002);
    assert_eq!(screen(&small), "card");
    assert_eq!(runs(&mut small), 0);
    // Large enough: now it is seen, and the dwell starts now.
    see_at(&mut small, (1280.0, 1600.0), 4000);
    assert!(small.since.is_some());
    let verify = bounds(&mut small, Role::Button, "Verify");
    down(&mut small, verify, 4100);
    up(&mut small, verify, 4101);
    assert_eq!(runs(&mut small), 0);
    see_at(&mut small, (1280.0, 1600.0), 4600);
    down(&mut small, verify, 4600);
    up(&mut small, verify, 4601);
    assert_eq!(runs(&mut small), 1);
}

/// A frame as the shell asks for it for a window of `size`, presented at `ms`.
fn window_at(app: &mut App, size: (f32, f32), ms: u64) -> f64 {
    let scale = app.frame(size.0, size.1, 1.0).scale;
    app.show(at(ms));
    scale
}

/// A window the long card fits zoomed, and one where it is drawn at 1×.
const ZOOMED: (f32, f32) = (1920.0, 1200.0);
const FALLEN_BACK: (f32, f32) = (1280.0, 800.0);

/// A plan card that has been up for longer than the dwell, in a window of `size`.
fn read_card(size: (f32, f32), big_screen: bool) -> App {
    let mut app = super::tests::app();
    if big_screen {
        app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    }
    script(&mut app, "game.update", long_plan(7));
    invoke_update(&mut app);
    window_at(&mut app, size, 1000);
    assert!(app.since.is_some());
    app
}

/// Clicks the card's Verify where it is on the display.
fn click_verify(app: &mut App, ms: u64) {
    let verify = bounds(app, Role::Button, "Verify");
    down(app, verify, ms);
    up(app, verify, ms + 1);
}

#[test]
fn a_screen_that_changed_geometry_starts_its_dwell_again() {
    for (big_screen, before, after) in [
        // Across the fallback to 1×, both ways.
        (true, ZOOMED, FALLEN_BACK),
        (true, FALLEN_BACK, ZOOMED),
        // A plain resize at 1×.
        (false, ZOOMED, FALLEN_BACK),
    ] {
        let mut app = read_card(before, big_screen);

        window_at(&mut app, after, 2000);
        click_verify(&mut app, 2100);
        tap_enter_without_a_frame(&mut app, 2150);

        assert_eq!(screen(&app), "card", "{before:?} to {after:?}");
        assert_eq!(runs(&mut app), 0, "{before:?} to {after:?}");
        window_at(&mut app, after, 2700);
        click_verify(&mut app, 2700);
        assert_eq!(runs(&mut app), 1, "after the dwell");
    }
}

#[test]
fn a_screen_drawn_at_1x_gives_the_skin_that_page_s_size() {
    // Zoomed 1.75 times where the card fits; where it doesn't, the whole frame is drawn
    // at 1×, so a skin may pick another layout under the same dialog.
    for (size, says) in [(ZOOMED, (987.0, 617.0)), (FALLEN_BACK, (1280.0, 800.0))] {
        let mut app = read_card(size, true);
        assert_eq!(super::compact::area(&mut app), says, "{size:?}");
        assert_eq!(screen(&app), "card");
        window_at(&mut app, size, 2000);
        assert_eq!(
            super::compact::area(&mut app),
            says,
            "{size:?}, drawn again"
        );
    }
}

#[test]
fn a_screen_redrawn_in_another_mode_starts_its_dwell_again() {
    // Default is drawn dark where nothing asks for a mode.
    let mut app = read_card(FALLEN_BACK, false);
    app.set_mode("light");
    window_at(&mut app, FALLEN_BACK, 2000);
    click_verify(&mut app, 2100);
    tap_enter_without_a_frame(&mut app, 2150);
    // Still inside 500 ms of the recoloured frame.
    click_verify(&mut app, 2490);
    assert_eq!(screen(&app), "card");
    assert_eq!(runs(&mut app), 0);
    window_at(&mut app, FALLEN_BACK, 2700);
    click_verify(&mut app, 2700);
    assert_eq!(runs(&mut app), 1, "after the dwell");
}

/// A card past its dwell in a window that follows `desktop`, with nothing chosen.
fn read_card_following(desktop: &Desktop) -> App {
    let mut app = read_card(FALLEN_BACK, false).with_desktop(desktop.clone());
    window_at(&mut app, FALLEN_BACK, 1550);
    app
}

#[test]
fn a_screen_the_desktop_redraws_starts_its_dwell_again() {
    let light = Preference::Mode(Some(Mode::Light));
    let desktop = Desktop::default();
    let mut app = read_card_following(&desktop);
    assert!(desktop.hear(light));
    assert!(app.wake(), "a frame is asked for");
    window_at(&mut app, FALLEN_BACK, 2000);
    click_verify(&mut app, 2100);
    tap_enter_without_a_frame(&mut app, 2150);
    click_verify(&mut app, 2490);
    assert_eq!(runs(&mut app), 0);
    window_at(&mut app, FALLEN_BACK, 2700);
    click_verify(&mut app, 2700);
    assert_eq!(runs(&mut app), 1, "after the dwell");

    // A press held while the desktop turns.
    let desktop = Desktop::default();
    let mut app = read_card_following(&desktop);
    let verify = bounds(&mut app, Role::Button, "Verify");
    down(&mut app, verify, 1600);
    assert!(desktop.hear(light));
    app.wake();
    window_at(&mut app, FALLEN_BACK, 1610);
    up(&mut app, verify, 2900);
    assert_eq!(runs(&mut app), 0, "held");
}

#[test]
fn a_screen_redrawn_by_a_skin_of_another_mode_starts_its_dwell_again() {
    let (_tmp, skins) = installed();
    light(&skins);
    let mut app = read_card(FALLEN_BACK, false);
    app.skins = Some(skins);
    app.show_skin("paper").expect("it loads");
    window_at(&mut app, FALLEN_BACK, 2000);
    click_verify(&mut app, 2100);
    click_verify(&mut app, 2490);
    assert_eq!(runs(&mut app), 0);
    window_at(&mut app, FALLEN_BACK, 2700);
    click_verify(&mut app, 2700);
    assert_eq!(runs(&mut app), 1, "after the dwell");
}

#[test]
fn a_press_held_across_a_change_of_mode_does_nothing() {
    // Space: focus Verify, hold the key, switch, release.
    let mut app = read_card(ZOOMED, false);
    for ms in 0..6 {
        if focused(&mut app).is_some_and(|key| key == dialog::CONFIRM) {
            break;
        }
        tap(&mut app, Key::Tab, 1600 + ms * 10);
    }
    window_at(&mut app, ZOOMED, 1700);
    key_down(&mut app, Key::Space, 1800);
    app.set_mode("light");
    window_at(&mut app, ZOOMED, 1810);
    app.input(Input::KeyUp { key: Key::Space }, at(2900));
    assert_eq!(runs(&mut app), 0, "Space");

    // The pointer: down on Verify, switch, up on it.
    let mut app = read_card(ZOOMED, false);
    let verify = bounds(&mut app, Role::Button, "Verify");
    down(&mut app, verify, 1600);
    app.set_mode("light");
    window_at(&mut app, ZOOMED, 1610);
    up(&mut app, verify, 2900);
    assert_eq!(runs(&mut app), 0, "the pointer");
}

#[test]
fn a_hold_starts_over_when_the_mode_changes() {
    let mut app = hold_screen();
    window_at(&mut app, ZOOMED, 2000);
    window_at(&mut app, ZOOMED, 2600);
    for ms in 0..6 {
        if focused(&mut app).is_some_and(|key| key == dialog::HOLD_BUTTON) {
            break;
        }
        tap(&mut app, Key::Tab, 2700 + ms * 10);
    }
    window_at(&mut app, ZOOMED, 2800);
    key_down(&mut app, Key::Space, 3400);
    window_at(&mut app, ZOOMED, 3410);
    window_at(&mut app, ZOOMED, 3700);
    assert!(app.holding.is_some(), "holding");

    app.set_mode("light");
    window_at(&mut app, ZOOMED, 3800);

    assert!(app.holding.is_none(), "stopped");
    for ms in [4300, 4800, 5300, 5800] {
        window_at(&mut app, ZOOMED, ms);
    }
    assert_eq!(runs(&mut app), 0);
}

#[test]
fn a_change_that_leaves_the_mode_drawn_keeps_the_screen_armed() {
    // Asking for what is drawn already.
    let mut app = read_card(FALLEN_BACK, false);
    app.set_mode("dark");
    window_at(&mut app, FALLEN_BACK, 2000);
    click_verify(&mut app, 2001);
    assert_eq!(runs(&mut app), 1, "asked for");

    // The desktop flips under a choice.
    let desktop = Desktop::default();
    let mut app = read_card(FALLEN_BACK, false).with_desktop(desktop.clone());
    app.set_mode("dark");
    window_at(&mut app, FALLEN_BACK, 1700);
    assert!(desktop.hear(Preference::Mode(Some(Mode::Light))));
    app.wake();
    window_at(&mut app, FALLEN_BACK, 2000);
    click_verify(&mut app, 2001);
    assert_eq!(runs(&mut app), 1, "the desktop under a choice");

    // A skin with one mode has nothing to switch to.
    let (_tmp, skins) = installed();
    light(&skins);
    let mut app = read_card(FALLEN_BACK, false);
    app.skins = Some(skins);
    app.show_skin("paper").expect("it loads");
    window_at(&mut app, FALLEN_BACK, 2000);
    window_at(&mut app, FALLEN_BACK, 2600);
    app.set_mode("dark");
    window_at(&mut app, FALLEN_BACK, 3000);
    click_verify(&mut app, 3001);
    assert_eq!(runs(&mut app), 1, "one mode");
}

fn tap_enter_without_a_frame(app: &mut App, ms: u64) {
    key_down(app, Key::Enter, ms);
    app.input(Input::KeyUp { key: Key::Enter }, at(ms + 1));
}

#[test]
fn the_card_s_sizes_are_the_ones_the_tests_mean() {
    let zoomed = window_at(&mut read_card(ZOOMED, true), ZOOMED, 1001);
    let fallen = window_at(&mut read_card(FALLEN_BACK, true), FALLEN_BACK, 1001);
    assert!(zoomed > 1.0 && fallen == 1.0, "{zoomed} {fallen}");
}

#[test]
fn the_same_geometry_again_keeps_the_dwell() {
    let mut app = read_card(ZOOMED, true);
    window_at(&mut app, ZOOMED, 2000);
    click_verify(&mut app, 2001);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_press_held_across_a_change_of_geometry_does_nothing() {
    // Space: focus Verify, hold the key, resize, release.
    let mut app = read_card(ZOOMED, false);
    for ms in 0..6 {
        if focused(&mut app).is_some_and(|key| key == dialog::CONFIRM) {
            break;
        }
        tap(&mut app, Key::Tab, 1600 + ms * 10);
    }
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CONFIRM));
    window_at(&mut app, ZOOMED, 1700);
    key_down(&mut app, Key::Space, 1800);
    window_at(&mut app, FALLEN_BACK, 1810);
    app.input(Input::KeyUp { key: Key::Space }, at(2900));
    assert_eq!(runs(&mut app), 0, "Space");

    // The pointer: down on Verify, resize, up where Verify is now.
    let mut app = read_card(ZOOMED, false);
    let verify = bounds(&mut app, Role::Button, "Verify");
    down(&mut app, verify, 1600);
    window_at(&mut app, FALLEN_BACK, 1610);
    let moved = bounds(&mut app, Role::Button, "Verify");
    move_to(&mut app, moved, 2900);
    up(&mut app, moved, 2900);
    assert_eq!(runs(&mut app), 0, "the pointer");
}

#[test]
fn a_hold_starts_over_when_the_geometry_changes() {
    let mut app = hold_screen();
    window_at(&mut app, ZOOMED, 2000);
    window_at(&mut app, ZOOMED, 2600);
    // By key: a pointer hold ends anyway once its button is not under the pointer.
    for ms in 0..6 {
        if focused(&mut app).is_some_and(|key| key == dialog::HOLD_BUTTON) {
            break;
        }
        tap(&mut app, Key::Tab, 2700 + ms * 10);
    }
    window_at(&mut app, ZOOMED, 2800);
    key_down(&mut app, Key::Space, 3400);
    window_at(&mut app, ZOOMED, 3410);
    window_at(&mut app, ZOOMED, 3700);
    assert!(app.holding.is_some(), "holding");

    // Not up yet: the resize comes half way through the hold.
    window_at(&mut app, FALLEN_BACK, 3800);

    assert!(app.holding.is_none(), "stopped");
    for ms in [4300, 4800, 5300, 5800] {
        window_at(&mut app, FALLEN_BACK, ms);
    }
    assert_eq!(runs(&mut app), 0);
}

/// The update's card with `warnings`, in a window of `size` OS logical px, as the shell
/// asks for it: whether it can be answered, and the scale it was drawn at.
fn card_in(size: (f32, f32), warnings: usize, big_screen: bool) -> (bool, f64) {
    let mut app = super::tests::app();
    if big_screen {
        app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    }
    script(&mut app, "game.update", long_plan(warnings));
    // No frame of another size first: the first that shows the card is this one.
    invoke_update(&mut app);
    let scale = app.frame(size.0, size.1, 1.0).scale;
    let drawn = app.pending.dialog.as_ref().expect("a card");
    let answerable = drawn.answerable();
    app.show(at(1000));
    assert_eq!(
        app.since.is_some(),
        answerable,
        "presented only if all of it is"
    );
    (answerable, scale)
}

/// A pull's card with the app's count line for `skipped` save locations that can't be
/// synced (#1040) and two of the run's other warnings: whether it can be answered in a
/// window of `size`, once it is drawn with that line.
fn saves_card_in(size: (f32, f32), skipped: usize) -> bool {
    use gogo::cloud::locations::{SkipReason, Skipped};
    let all: Vec<Skipped> = (0..skipped)
        .map(|i| Skipped {
            name: format!("location-{i}"),
            location: format!("<?INSTALL?>/../location-{i}"),
            message: SkipReason::EscapesPrefix.to_string(),
            reason: SkipReason::EscapesPrefix,
        })
        .collect();
    let line = crate::core::skipped_warning(&all).expect("a count line");
    let mut plan = long_plan(0);
    plan.plan.verb = "Pull".to_owned();
    plan.plan.title = "Pull the saves".to_owned();
    plan.plan.steps.truncate(3);
    plan.plan.warnings = vec![
        "Skipped and left alone: 2 files".to_owned(),
        "The game was rolled back since the last sync".to_owned(),
        line.clone(),
    ];
    let mut app = super::tests::app();
    script(&mut app, "game.update", plan);
    invoke_update(&mut app);
    app.frame(size.0, size.1, 1.0);
    let answerable = app.pending.dialog.as_ref().expect("a card").answerable();
    app.show(at(1000));
    assert!(
        heard(&mut app, &format!("Warning: {line}")),
        "the card has `{line}`"
    );
    answerable
}

#[test]
fn a_pull_card_that_counts_skipped_locations_fits_the_smallest_window() {
    for skipped in [1, 4, 120] {
        assert!(
            saves_card_in(SMALL, skipped),
            "{skipped} skipped at 640x400"
        );
    }
}

#[test]
fn a_card_in_a_scaled_down_window_stays_scaled_down_whether_or_not_it_fits() {
    // The fallback to 1x only undoes a zoom above 1: under 640x400 it would lay the
    // card out in less than the smallest window.
    for warnings in [0, 3, 40] {
        let (_, scale) = card_in((320.0, 200.0), warnings, false);
        assert_eq!(scale, 0.5, "{warnings} warnings");
    }
    let (answerable, scale) = card_in((320.0, 200.0), 40, false);
    assert!(!answerable, "a card too long for the smallest window");
    assert_eq!(scale, 0.5);
}

#[test]
fn big_screen_in_a_window_wide_but_not_high_enough_lays_the_fallback_out_at_the_least_size() {
    // 1000x300: margins and zoom < 1 both hold, and the card cannot be answered, so the
    // frame falls back to 1x. It is laid out at 1000x400, not 1000x300.
    let mut app = super::tests::app();
    app.set_flag(GuiFlag::BigScreen, &Value::Bool(true));
    script(&mut app, "game.update", long_plan(40));
    invoke_update(&mut app);
    let scale = app.frame(1000.0, 300.0, 1.0).scale;
    assert!(!app.pending.dialog.as_ref().expect("a card").answerable());
    assert_eq!(scale, 1.0, "the fallback is drawn at 1x");
    assert_eq!(app.pending.safe, (0.0, 0.0));
    let screen = app.pending.screen.as_ref().expect("a screen");
    let root = screen.tree.iter().next().expect("a root");
    let laid = screen.laid.rect(root).expect("a box");
    assert_eq!((laid.width(), laid.height()), (1000.0, 400.0));
}

#[test]
fn big_screen_never_leaves_a_card_that_could_be_answered_without_it_unanswerable() {
    let sizes = [
        SMALL,
        (800.0, 500.0),
        (960.0, 600.0),
        (1280.0, 800.0),
        (1920.0, 1080.0),
    ];
    let (mut zoomed, mut fell_back) = (false, false);
    for size in sizes {
        for warnings in [0, 1, 3, 5, 7, 9, 12, 40] {
            let (plain, one) = card_in(size, warnings, false);
            let (big, scale) = card_in(size, warnings, true);
            assert_eq!(one, 1.0);
            assert_eq!(big, plain, "{size:?} with {warnings} warnings");
            zoomed |= scale > 1.0;
            fell_back |= size.0 >= 1280.0 && scale == 1.0;
        }
    }
    assert!(zoomed && fell_back, "{zoomed} {fell_back}");
}

/// Starts the update where every frame, the first too, is of the smallest window.
fn start_small(app: &mut App) {
    invoke_update(app);
    see_at(app, SMALL, 1000);
}

/// A real press starts the update; no frame is built.
fn invoke_update(app: &mut App) {
    let nowhere = (-10.0, -10.0);
    down(app, nowhere, 1000);
    up(app, nowhere, 1000);
    let spec = actions::action("game.update").expect("an action");
    let event = act::number(app.interaction.latest());
    app.invoke(&Invocation::new(spec).arg("id", Value::str("1")), event);
}

#[test]
fn esc_and_cancel_leave_every_screen_and_run_nothing() {
    let prompts = [
        confirm_question(),
        PromptSpec::Text {
            wording: WORDING,
            label: "Name".to_owned(),
            default: String::new(),
        },
        PromptSpec::Secret {
            wording: WORDING,
            label: "Key".to_owned(),
        },
        PromptSpec::Choice {
            label: "Which?".to_owned(),
            options: vec!["one".to_owned()],
        },
        PromptSpec::Conflicts {
            files: vec![ConflictFile {
                id: "a.sav".to_owned(),
                name: "a.sav".to_owned(),
                local: "l".to_owned(),
                cloud: "c".to_owned(),
                choices: vec![Side::Local, Side::Cloud],
            }],
        },
    ];
    for by_esc in [true, false] {
        let leave = |app: &mut App| {
            if by_esc {
                escape(app, 5000);
            } else {
                click(app, "Cancel", 5000);
            }
        };
        for spec in prompts.clone() {
            let mut app = app();
            let answered = job_asks(&mut app, spec.clone());
            app.wake();
            see(&mut app, 1000);
            leave(&mut app);
            assert_eq!(answers(&answered), [None], "{spec:?} esc: {by_esc}");
        }

        let mut planning = app();
        planning.data.backend_mut().hold_plans = true;
        start(&mut planning, "game.update", &[], 1000);
        assert_eq!(screen(&planning), "planning");
        assert!(!heard(&mut planning, "Verify files"));
        leave(&mut planning);
        assert_eq!(screen(&planning), "none");
        assert_eq!(runs(&mut planning), 0);

        let mut card = app();
        start(&mut card, "game.update", &[], 1000);
        leave(&mut card);
        assert_eq!(screen(&card), "none");
        assert_eq!(runs(&mut card), 0);
        assert!(heard(&mut card, "Verify files"), "the page is back");

        let mut typed = app();
        script(&mut typed, "game.remove", destructive("Remove"));
        start(&mut typed, "game.remove", &[], 1000);
        click(&mut typed, "Remove", 1600);
        leave(&mut typed);
        assert_eq!(screen(&typed), "none");
        assert_eq!(runs(&mut typed), 0);

        let mut hold = hold_screen();
        leave(&mut hold);
        assert_eq!(screen(&hold), "none");
        assert_eq!(runs(&mut hold), 0);
    }
}

#[test]
fn enter_on_cancel_cancels_a_plan_card() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    tap(&mut app, Key::Tab, 1600);
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CANCEL));
    tap(&mut app, Key::Enter, 1700);
    assert_eq!(screen(&app), "none");
    assert_eq!(runs(&mut app), 0);
}

#[test]
fn errors_wait_behind_an_open_dialog_and_only_the_user_dismisses_them() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    app.data
        .failures()
        .report(ErrorView::failed("It broke", "the disk is full"));
    app.wake();
    see(&mut app, 1100);
    assert_eq!(screen(&app), "card", "the dialog stays on top");
    assert!(!heard(&mut app, "It broke"));
    escape(&mut app, 1200);
    assert_eq!(screen(&app), "error");
    assert!(has_role(&mut app, Role::AlertDialog));
    assert!(heard(&mut app, "It broke"));
    assert!(heard(&mut app, "the disk is full"));
    assert!(!heard(&mut app, "Verify files"));
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CLOSE));
    for ms in [2000, 60_000] {
        app.wake();
        see(&mut app, ms);
        assert_eq!(screen(&app), "error");
    }
    click(&mut app, "Close", 61_000);
    assert_eq!(screen(&app), "none");
}

#[test]
fn esc_dismisses_an_error_once_it_is_on_the_display() {
    let mut app = app();
    app.data
        .failures()
        .report(ErrorView::failed("It broke", "no"));
    app.wake();
    escape_without_a_frame(&mut app, 900);
    assert_eq!(screen(&app), "error");
    see(&mut app, 1000);
    escape(&mut app, 1001);
    assert_eq!(screen(&app), "error", "not read yet");
    escape(&mut app, 1600);
    assert_eq!(screen(&app), "none");
}

#[test]
fn a_double_enter_does_not_close_the_error_it_brought_up() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    // What was fine when the card was made is refused at the confirmation.
    app.data.backend_mut().plans.insert(
        "game.update",
        Err(ErrorView::failed("Refused", "writing is off now")),
    );
    tap(&mut app, Key::Enter, 1600);
    assert_eq!(screen(&app), "error");
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::CLOSE));
    tap(&mut app, Key::Enter, 1700);
    assert_eq!(screen(&app), "error");
    assert!(heard(&mut app, "writing is off now"));
    click(&mut app, "Close", 1800);
    assert_eq!(screen(&app), "error", "a click is no faster");
    assist(&mut app, Role::Button, "Close", Action::Click, None, 1900);
    assert_eq!(screen(&app), "error", "nor is a screen reader's");
    tap(&mut app, Key::Enter, 2200);
    assert_eq!(screen(&app), "none");
    assert_eq!(runs(&mut app), 0);
}

#[test]
fn a_double_esc_does_not_close_the_error_queued_behind_a_dialog() {
    let mut app = app();
    start(&mut app, "game.update", &[], 1000);
    app.data
        .failures()
        .report(ErrorView::failed("It broke", "no"));
    app.wake();
    see(&mut app, 1100);
    escape(&mut app, 1600);
    assert_eq!(screen(&app), "error");
    escape(&mut app, 1700);
    assert_eq!(screen(&app), "error");
    escape(&mut app, 2200);
    assert_eq!(screen(&app), "none");
}

#[test]
fn an_error_too_large_for_the_window_can_still_be_closed_after_the_wait() {
    let mut app = app();
    app.data
        .failures()
        .report(ErrorView::failed("It broke", "very long ".repeat(500)));
    app.wake();
    see_at(&mut app, SMALL, 1000);
    assert!(heard(&mut app, "Make the window larger"));
    let esc = |app: &mut App, ms| {
        escape_without_a_frame(app, ms);
        see_at(app, SMALL, ms + 2);
    };
    esc(&mut app, 1100);
    assert_eq!(screen(&app), "error");
    esc(&mut app, 1600);
    assert_eq!(screen(&app), "none");
}

#[test]
fn a_hold_that_interaction_ends_with_a_new_frame_is_stopped_at_once() {
    let mut app = hold_screen();
    let button = bounds(&mut app, Role::Button, HOLD_LABEL);
    down(&mut app, button, 2300);
    see(&mut app, 2310);
    assert!(app.holding.is_some());
    app.draw((900.0, 600.0));
    // Taking the frame over alone, before anything else looks at the hold.
    app.take_over();
    assert!(app.holding.is_none());
    app.data.tick(at(5000));
    assert_eq!(runs(&mut app), 0, "the model's hold is stopped too");
}

#[test]
fn a_hold_interaction_no_longer_has_is_not_ticked() {
    let mut app = hold_screen();
    let button = bounds(&mut app, Role::Button, HOLD_LABEL);
    down(&mut app, button, 2300);
    see(&mut app, 2310);
    // Interaction lets go and the intent saying so is lost.
    let shown = app.shown.clone();
    let layers = shown.layers();
    let frame = Layers { layers: &layers };
    app.interaction.handle(Input::FocusLost, at(2320), &frame);
    assert!(app.holding.is_some());
    frames(&mut app, 2350, 4000);
    assert!(app.holding.is_none());
    assert_eq!(runs(&mut app), 0);
}

#[test]
fn esc_cancels_even_when_nothing_about_a_dialog_can_be_built() {
    let mut app = app();
    app.break_dialogs = true;
    app.break_panels = true;
    let answered = job_asks(&mut app, confirm_question());
    app.wake();
    see(&mut app, 1000);
    assert_eq!(screen(&app), "prompt");
    assert!(answers(&answered).is_empty());
    assert!(heard(&mut app, "A question could not be shown"));
    assert!(!heard(&mut app, "Verify files"));
    tap(&mut app, Key::Enter, 1100);
    assert!(answers(&answered).is_empty());
    escape(&mut app, 1200);
    assert_eq!(answers(&answered), [None]);
}

#[test]
fn every_control_of_a_dialog_says_what_it_does() {
    let mut app = app();
    script(&mut app, "game.update", long_plan(1));
    start(&mut app, "game.update", &[], 1000);
    see_at(&mut app, SMALL, 1000);
    let dialog = app.shown.dialog.clone().expect("a dialog");
    let layer = dialog.layer();
    let mut controls = 0;
    for id in layer.tree.iter() {
        let node = layer.tree.get(id).expect("a node");
        if node.a11y.focusable || node.a11y.disabled {
            controls += 1;
            assert!(layer.action_identity(id).is_some(), "{:?}", node.a11y.name);
        }
    }
    assert_eq!(controls, 4, "Previous, Next, Cancel and the verb");
    // One screen is one layer, whatever page it is on.
    click_small(&mut app, "Next", 1100);
    assert_eq!(
        app.shown.dialog.as_ref().expect("a dialog").layer().id,
        layer.id
    );
}

fn click_small(app: &mut App, label: &str, ms: u64) {
    let point = bounds(app, Role::Button, label);
    down(app, point, ms);
    up(app, point, ms);
    see_at(app, SMALL, ms);
}

#[test]
fn under_a_dialog_the_page_takes_nothing() {
    let mut app = app();
    let verify = bounds(&mut app, Role::Button, "Verify files");
    let tab = bounds(&mut app, Role::Tab, "Builds");
    start(&mut app, "game.update", &[], 1000);
    for (point, ms) in [(verify, 1600), (tab, 1700)] {
        down(&mut app, point, ms);
        up(&mut app, point, ms + 1);
        see(&mut app, ms + 2);
    }
    assert_eq!(runs(&mut app), 0);
    assert_eq!(app.page.ui("tab"), Some(&Value::str("overview")));
    assert_eq!(screen(&app), "card");
}

/// A press of `key` with the platform's shortcut modifier.
fn chord(app: &mut App, key: char, shift: bool, ms: u64) {
    let mods = Modifiers {
        ctrl: cfg!(not(target_os = "macos")),
        meta: cfg!(target_os = "macos"),
        shift,
        ..Modifiers::default()
    };
    let key = Key::Char(key);
    app.input(
        Input::KeyDown {
            key,
            mods,
            repeat: false,
        },
        at(ms),
    );
    app.input(Input::KeyUp { key }, at(ms + 1));
    see(app, ms + 2);
}

fn type_text(app: &mut App, text: &str, ms: u64) {
    app.input(Input::Text(text.to_owned()), at(ms));
    see(app, ms + 1);
}

fn copied(app: &mut App) -> Option<String> {
    app.copied().map(|text| text.as_str().to_owned())
}

fn field_text(app: &App) -> String {
    app.entry.buffer.as_ref().expect("a field").text()
}

#[test]
fn a_field_is_edited_at_its_caret_and_copied_from() {
    let (mut app, answered) = app_with_text_prompt();
    see(&mut app, 1000);
    click_field(&mut app, "Name", 1100);
    assert_eq!(copied(&mut app), None, "a click copies nothing");
    tap(&mut app, Key::Home, 1110);
    type_text(&mut app, "A ", 1120);
    assert_eq!(field_text(&app), "A before");
    chord(&mut app, 'a', false, 1130);
    chord(&mut app, 'c', false, 1140);
    assert_eq!(copied(&mut app).as_deref(), Some("A before"));
    assert_eq!(copied(&mut app), None, "handed over once");
    chord(&mut app, 'x', false, 1150);
    assert_eq!(copied(&mut app).as_deref(), Some("A before"));
    assert_eq!(field_text(&app), "");
    chord(&mut app, 'c', false, 1160);
    assert_eq!(copied(&mut app), None, "nothing selected");
    chord(&mut app, 'z', false, 1170);
    assert_eq!(field_text(&app), "A before");
    chord(&mut app, 'z', true, 1180);
    assert_eq!(field_text(&app), "");
    // Pasted where the caret is.
    type_text(&mut app, "[]", 1190);
    tap(&mut app, Key::ArrowLeft, 1200);
    chord(&mut app, 'v', false, 1600);
    app.pasted(Some(Zeroizing::new("in".to_owned())));
    see(&mut app, 1610);
    assert_eq!(field_text(&app), "[in]");
    assert!(heard(&mut app, "[in]"));
    click(&mut app, "Answer", 1700);
    assert_eq!(
        answers(&answered),
        [Some(PromptAnswer::Text("[in]".to_owned()))]
    );
}

#[test]
fn a_long_value_stays_in_the_field_with_its_caret() {
    let (mut app, _) = app_with_text_prompt();
    see(&mut app, 1000);
    click_field(&mut app, "Name", 1100);
    let narrow = bounds(&mut app, Role::TextInput, "Name");
    type_text(&mut app, &"m".repeat(200), 1110);
    assert_eq!(bounds(&mut app, Role::TextInput, "Name"), narrow);
    assert!(app.entry.scroll > 0.0);
    // A click at the left edge puts the caret into the part that is in view.
    tap(&mut app, Key::Home, 1120);
    assert_eq!(app.entry.scroll, 0.0);
    assert!(app.shown.dialog.as_ref().is_some_and(|d| d.answerable()));
}

#[test]
fn nothing_can_be_typed_edited_or_copied_on_the_secret_screen() {
    let mut app = app();
    let answered = job_asks(
        &mut app,
        PromptSpec::Secret {
            wording: WORDING,
            label: "The key".to_owned(),
        },
    );
    app.wake();
    see(&mut app, 1000);
    click(&mut app, "Paste", 1600);
    app.pasted(Some(Zeroizing::new("sesame".to_owned())));
    see(&mut app, 1610);
    assert!(app.entry.buffer.is_none(), "no editor holds a secret");
    type_text(&mut app, "typed", 1620);
    for (i, key) in ['a', 'c', 'x', 'z', 'y'].into_iter().enumerate() {
        chord(&mut app, key, false, 1630 + 10 * i as u64);
        assert_eq!(copied(&mut app), None, "{key}");
    }
    tap(&mut app, Key::Delete, 1690);
    assert!(app.entry.buffer.is_none());
    assert!(!app.dump().contains("sesame"));
    click(&mut app, "Answer", 1700);
    assert_eq!(
        answers(&answered),
        [Some(PromptAnswer::Secret(gogo_gui_model::Secret::new(
            "sesame"
        )))]
    );
}

fn compose(app: &mut App, text: &str, ms: u64) {
    app.input(
        Input::Ime(ImeInput::Preedit {
            text: text.to_owned(),
            cursor: Some((text.len(), text.len())),
        }),
        at(ms),
    );
    see(app, ms + 1);
}

/// What winit sends for a result: the composition cleared, then the text.
fn commit(app: &mut App, text: &str, ms: u64) {
    compose(app, "", ms);
    app.input(Input::Ime(ImeInput::Commit(text.to_owned())), at(ms + 2));
    see(app, ms + 3);
}

#[test]
fn an_input_method_composes_in_the_field_and_only_its_result_counts() {
    let mut app = app();
    script(&mut app, "game.remove", destructive("Remove"));
    start(&mut app, "game.remove", &[], 1000);
    click(&mut app, "Remove", 1600);
    see(&mut app, 2300);
    assert_eq!(app.ime_area(), None, "no field has focus");
    let field = "Type the title: Example Game";
    click_field(&mut app, field, 2400);
    let first = app.ime_area().expect("the input method is wanted");
    assert!(first.height > 10.0 && first.x > 0.0, "{first:?}");

    compose(&mut app, "Example Game", 2410);
    assert!(disabled(&mut app, "Remove"), "not typed until committed");
    assert_eq!(field_text(&app), "");
    // The keys are the input method's: neither the dialog nor the field takes them.
    tap(&mut app, Key::Escape, 2420);
    tap(&mut app, Key::Backspace, 2430);
    assert_eq!(screen(&app), "strong");
    commit(&mut app, "Example Game", 2440);
    assert_eq!(field_text(&app), "Example Game");
    assert!(!disabled(&mut app, "Remove"));
    let after = app.ime_area().expect("still");
    assert!(after.x > first.x, "it follows the caret: {after:?}");
    assert_eq!(runs(&mut app), 0, "a commit answers nothing");

    // Tab is the input method's too; a press elsewhere gives the composition up.
    compose(&mut app, "zz", 2450);
    tap(&mut app, Key::Tab, 2460);
    assert_eq!(focused(&mut app).as_deref(), Some(dialog::FIELD));
    click(&mut app, "Cancel", 2900);
    assert_eq!(screen(&app), "none");
    assert_eq!(app.ime_area(), None);
}

#[test]
fn assistive_technology_selects_in_a_field_and_replaces() {
    let (mut app, _) = app_with_text_prompt();
    see(&mut app, 1000);
    let value = ActionData::Value("x".into());
    assist(
        &mut app,
        Role::TextInput,
        "Name",
        Action::ReplaceSelectedText,
        Some(value),
        1100,
    );
    assert_eq!(field_text(&app), "beforex", "at the caret, the end");
}

#[test]
fn the_secret_screen_never_asks_for_an_input_method() {
    let mut app = app();
    let _answered = job_asks(
        &mut app,
        PromptSpec::Secret {
            wording: WORDING,
            label: "The key".to_owned(),
        },
    );
    app.wake();
    see(&mut app, 1000);
    for (i, ms) in [1100, 1200, 1300, 1400].into_iter().enumerate() {
        assert_eq!(app.ime_area(), None, "after {i} tabs");
        tap(&mut app, Key::Tab, ms);
    }
    compose(&mut app, "typed", 1500);
    commit(&mut app, "typed", 1510);
    assert!(app.entry.buffer.is_none());
    assert_eq!(app.entry.code, None);
    assert!(!app.dump().contains("typed"));
}

/// A chooser that opens nothing: the test says what came of each question.
#[derive(Clone, Default)]
struct Chooser(Arc<Mutex<Vec<(String, crate::desktop::Done)>>>);

impl crate::desktop::FolderChooser for Chooser {
    fn choose(&self, title: String, done: crate::desktop::Done) {
        self.0.lock().expect("not poisoned").push((title, done));
    }
}

impl Chooser {
    fn answer(&self, chosen: crate::desktop::Chosen) {
        let (_, done) = self.0.lock().expect("not poisoned").pop().expect("asked");
        done(chosen);
    }
}

#[test]
fn a_folder_question_opens_the_desktops_chooser_once_and_takes_its_pick() {
    use crate::desktop::Chosen;

    let chooser = Chooser::default();
    let mut app = app().with_chooser(chooser.clone(), || {});
    app.data.backend_mut().plan_questions.insert(
        "game.move",
        vec![PromptSpec::Folder {
            wording: WORDING,
            label: "Folder to move it into".to_owned(),
        }],
    );
    let ask = |app: &mut App, ms: u64| {
        start(app, "game.move", &[("target", Value::str("chosen"))], ms);
        app.wake();
        see(app, ms + 1);
    };

    ask(&mut app, 10);
    see(&mut app, 500);
    {
        let asked = chooser.0.lock().expect("not poisoned");
        assert_eq!(asked.len(), 1, "once, however often it is drawn");
        assert_eq!(asked[0].0, "Folder to move it into");
    }
    chooser.answer(Chosen::Picked("/games".to_owned()));
    app.wake();
    assert_eq!(
        app.data.backend().plan_answers.last(),
        Some(&vec![PromptAnswer::Text("/games".to_owned())])
    );
    // The pick only led to a plan card; nothing ran.
    assert_eq!(runs(&mut app), 0);
    assert!(matches!(app.data.modal(), Some(Modal::PlanCard { .. })));
    see(&mut app, 1000);
    escape(&mut app, 2000);
    assert!(app.data.modal().is_none());

    // The user closed the chooser: the question goes too.
    ask(&mut app, 3000);
    chooser.answer(Chosen::Cancelled);
    app.wake();
    assert!(app.data.modal().is_none());

    // No chooser on this desktop: the field is there to type into.
    ask(&mut app, 4000);
    chooser.answer(Chosen::Unavailable);
    app.wake();
    assert!(matches!(
        app.data.modal(),
        Some(Modal::Prompt {
            spec: PromptSpec::Folder { .. },
            ..
        })
    ));
}

// ---- the inline plan card of the Default skin's Updates page ----

/// The name of the inline card's confirm: the plan's verb, then its title.
const INLINE_CONFIRM: &str = "Do: Do it?";
const INLINE_CANCEL: &str = "Cancel: Do it?";

/// Goes to `route` as a skin's control would, and draws it.
pub(super) fn go(app: &mut App, route: &str, ms: u64) {
    click_at(app, (-10.0, -10.0), ms);
    let nav = Invocation::new(actions::action("nav.go").expect("nav.go"));
    let event = act::number(app.interaction.latest());
    app.invoke(&nav.arg("route", Value::str(route)), event);
    app.effects();
    see(app, ms);
}

/// The app on the Updates page, which has the Default skin's inline card ("Update all").
pub(super) fn updates_app() -> App {
    let mut app = app();
    go(&mut app, "updates", 500);
    app
}

/// An "Update all" plan of enough steps that a window ending just under its card is still
/// at least 500 px high, below which the skin lays itself out compactly.
pub(super) fn tall_plan() -> FakePlan {
    let mut plan = FakePlan::default();
    plan.plan.steps = (0..8)
        .map(|i| PlanStep {
            kind: StepKind::Info,
            text: format!("Step {i}"),
            bytes: None,
        })
        .collect();
    plan
}

/// [`updates_app`] with the card of [`tall_plan`].
fn tall_card_app() -> App {
    let mut app = app();
    script(&mut app, "updates.apply_all", tall_plan());
    go(&mut app, "updates", 500);
    app
}

/// The page drawn, the plan its card asked for taken, and the page drawn with it.
fn card_up(app: &mut App, ms: u64) {
    see(app, ms);
    app.wake();
    see(app, ms);
}

fn plans(app: &mut App) -> usize {
    app.data.backend().planned.len()
}

#[test]
fn an_inline_plan_card_shows_its_plan_and_confirms_after_the_dwell() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    assert_eq!(screen(&app), "none");
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    assert_eq!(plans(&mut app), 1, "planned once, not on every frame");
    let confirm = bounds(&mut app, Role::Button, INLINE_CONFIRM);
    down(&mut app, confirm, 1100);
    up(&mut app, confirm, 1101);
    see(&mut app, 1102);
    assert_eq!(runs(&mut app), 0, "too soon");
    click(&mut app, INLINE_CONFIRM, 1600);
    // Confirming plans once more to compare, then runs that plan.
    assert_eq!(runs(&mut app), 1);
    assert_eq!(screen(&app), "none");
}

#[test]
fn an_inline_confirm_needs_a_press_that_began_after_the_dwell_and_is_no_repeat() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    let confirm = bounds(&mut app, Role::Button, INLINE_CONFIRM);
    // Down before the dwell, up after it: it began too soon.
    down(&mut app, confirm, 1100);
    up(&mut app, confirm, 1700);
    see(&mut app, 1701);
    assert_eq!(runs(&mut app), 0);
    // A key repeating on the focused button does not count either.
    app.input(
        Input::KeyDown {
            key: Key::Enter,
            mods: Modifiers::default(),
            repeat: true,
        },
        at(1800),
    );
    app.input(Input::KeyUp { key: Key::Enter }, at(1801));
    see(&mut app, 1802);
    assert_eq!(runs(&mut app), 0);
    click(&mut app, INLINE_CONFIRM, 1900);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_modal_screen_ignores_the_inline_card_and_it_takes_a_new_dwell_after() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    start(&mut app, "game.update", &[], 1600);
    assert_eq!(screen(&app), "card");
    // The card of the modal is what answers; the inline one is not pressed through it.
    escape(&mut app, 1700);
    assert_eq!(screen(&app), "none");
    click(&mut app, INLINE_CONFIRM, 1710);
    assert_eq!(
        runs(&mut app),
        0,
        "the dwell starts when the page shows again"
    );
    click(&mut app, INLINE_CONFIRM, 2300);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_moved_inline_card_takes_a_new_dwell() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    let narrow = (1100.0, 800.0);
    see_at(&mut app, narrow, 1500);
    let confirm = bounds(&mut app, Role::Button, INLINE_CONFIRM);
    down(&mut app, confirm, 1600);
    up(&mut app, confirm, 1601);
    see_at(&mut app, narrow, 1602);
    assert_eq!(runs(&mut app), 0, "the window changed at 1500");
    down(&mut app, confirm, 2100);
    up(&mut app, confirm, 2101);
    see_at(&mut app, narrow, 2102);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn cancelling_an_inline_card_keeps_it_away_until_the_data_changes() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    click(&mut app, INLINE_CANCEL, 1600);
    see(&mut app, 1700);
    assert!(!heard(&mut app, "Nothing changes until you confirm."));
    assert_eq!(plans(&mut app), 1, "not planned again");
    // The data it was planned from changes.
    change_updates(&mut app);
    card_up(&mut app, 1800);
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    assert_eq!(plans(&mut app), 2);
}

/// Tab until the focus is on the control whose key holds `part`.
fn tab_to(app: &mut App, part: &str, mut ms: u64) {
    for _ in 0..80 {
        tap(app, Key::Tab, ms);
        ms += 3;
        if focused(app).is_some_and(|key| key.contains(part)) {
            return;
        }
    }
    panic!("no tab stop on {part}");
}

#[test]
fn a_card_partly_out_of_the_window_is_not_presented_and_needs_a_new_dwell_when_back() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    assert_eq!(app.inline.seen_count(), 1);
    // Too short for the page: the card is cut off by the window.
    see_at(&mut app, (1280.0, 200.0), 1500);
    assert_eq!(app.inline.seen_count(), 0);
    see(&mut app, 1600);
    assert_eq!(app.inline.seen_count(), 1);
    click(&mut app, INLINE_CONFIRM, 1700);
    assert_eq!(runs(&mut app), 0, "back at 1600");
    click(&mut app, INLINE_CONFIRM, 2300);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_popup_over_the_card_leaves_it_unarmed_until_it_is_closed_and_a_dwell_has_passed() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    super::commands::ctrl_k(&mut app, 1600);
    assert!(app.shown.popup.is_some());
    assert_eq!(app.inline.seen_count(), 0);
    escape(&mut app, 1700);
    assert!(app.shown.popup.is_none());
    // The palette read sources of its own, which planned the card again.
    card_up(&mut app, 1710);
    assert_eq!(app.inline.seen_count(), 1);
    click(&mut app, INLINE_CONFIRM, 1800);
    assert_eq!(runs(&mut app), 0);
    click(&mut app, INLINE_CONFIRM, 2400);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_plan_that_changes_under_a_focused_confirm_takes_the_focus_off_it_and_says_so() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    tab_to(&mut app, "confirm#", 1100);
    // The data changes and the plan with it.
    script(
        &mut app,
        "updates.apply_all",
        FakePlan {
            inputs: 7,
            ..FakePlan::default()
        },
    );
    change_updates(&mut app);
    card_up(&mut app, 1800);
    assert!(heard(&mut app, "The plan changed. Check it again."));
    assert!(focused(&mut app).is_none_or(|key| !key.contains("confirm#")));
    // No Enter can reach the new plan's Confirm from where the focus was.
    assert_eq!(runs(&mut app), 0);
    // The user presses it, once it has been up for the dwell: the line goes with the card.
    click(&mut app, INLINE_CONFIRM, 2500);
    assert_eq!(runs(&mut app), 1);
}

#[test]
fn a_new_plan_named_like_the_old_one_never_takes_the_old_confirm_s_focus_or_keys() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    tab_to(&mut app, "confirm#", 1100);
    let old = focused(&mut app).expect("the old Confirm");
    let card = old
        .split("/frame")
        .next()
        .expect("the card's key")
        .to_owned();
    // A new plan with the same verb and title, so the same accessible name.
    script(
        &mut app,
        "updates.apply_all",
        FakePlan {
            inputs: 3,
            ..FakePlan::default()
        },
    );
    change_updates(&mut app);
    card_up(&mut app, 1800);
    assert!(heard(&mut app, INLINE_CONFIRM), "named as before");
    assert!(heard(&mut app, "The plan changed. Check it again."));
    // The focus leaves the card: it goes on in the page's order, as when any focused
    // control goes away, and never onto a part of the new card.
    let now = focused(&mut app);
    assert!(
        now.as_deref().is_none_or(|key| !key.starts_with(&card)),
        "the focus left {old} for {now:?}"
    );
    // So Enter, even after the new card's dwell, confirms nothing on it.
    tap(&mut app, Key::Enter, 2500);
    assert!(
        app.data.backend().runs.is_empty(),
        "{:?}",
        app.data.backend().runs
    );
    // Enter pressed what the focus went to, which may open a screen of its own.
    if screen(&app) != "none" {
        escape(&mut app, 2510);
    }
    // Only a press of its own runs it, a dwell after the page shows again.
    click(&mut app, INLINE_CONFIRM, 3200);
    let runs: Vec<&str> = app
        .data
        .backend()
        .runs
        .iter()
        .map(|r| r.call.name())
        .collect();
    assert_eq!(runs, ["updates.apply_all"]);
}

/// The data the page was planned from changes.
fn change_updates(app: &mut App) {
    let backend = app.data.backend();
    let (key, slot) = backend
        .subscriptions
        .iter()
        .find(|(k, _)| k.name() == "updates")
        .expect("watched");
    let mut value = app.data.value_of(key).expect("a value");
    if let Value::List(rows) = &mut value
        && let Some(Value::Map(fields)) = rows.first_mut()
    {
        let n = app.data.backend().planned.len() as f64;
        fields.insert("changed".to_owned(), Value::Num(n));
    }
    slot.set(value);
    app.data.pump();
}

#[test]
fn a_press_on_a_frame_goes_to_the_plan_that_frame_showed() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    let cancel = bounds(&mut app, Role::Button, INLINE_CANCEL);
    // The data changes and a new frame is built but not shown: the old one is what the
    // user sees and presses.
    change_updates(&mut app);
    app.draw(SIZE);
    down(&mut app, cancel, 1700);
    up(&mut app, cancel, 1701);
    // It cancelled the plan it showed, which is already gone: the new one stands.
    app.wake();
    see(&mut app, 1800);
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    // Confirming on a frame of the old plan runs nothing either.
    let confirm = bounds(&mut app, Role::Button, INLINE_CONFIRM);
    change_updates(&mut app);
    app.draw(SIZE);
    down(&mut app, confirm, 2500);
    up(&mut app, confirm, 2501);
    assert_eq!(runs(&mut app), 0);
}

#[test]
fn a_plan_of_more_than_eight_steps_shows_no_card_and_arms_nothing() {
    let mut app = updates_app();
    let mut plan = FakePlan::default();
    plan.plan.steps = (0..9)
        .map(|i| PlanStep {
            kind: StepKind::Info,
            text: format!("Step {i}"),
            bytes: None,
        })
        .collect();
    script(&mut app, "updates.apply_all", plan);
    change_updates(&mut app);
    card_up(&mut app, 1000);
    assert!(!heard(&mut app, "Nothing changes until you confirm."));
    assert!(!heard(&mut app, INLINE_CONFIRM));
    assert_eq!(app.inline.seen_count(), 0);
}

#[test]
fn a_ui_change_keeps_the_preview_and_leaving_the_page_forgets_a_cancelled_one() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    app.set_ui("tab", Value::str("builds"));
    frame_at(&mut app, 1100);
    app.set_ui("tab", Value::str("overview"));
    card_up(&mut app, 1200);
    assert_eq!(plans(&mut app), 1, "not planned again");
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    // Cancelled, it is gone until the page is left.
    click(&mut app, INLINE_CANCEL, 1800);
    see(&mut app, 1900);
    assert!(!heard(&mut app, "Nothing changes until you confirm."));
    go(&mut app, "library", 1950);
    go(&mut app, "updates", 2010);
    card_up(&mut app, 2100);
    let route = app.data.location().route.clone();
    assert_eq!(route, "updates");
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    assert_eq!(plans(&mut app), 2);
}

fn frame_at(app: &mut App, ms: u64) {
    see(app, ms);
    app.wake();
    see(app, ms);
}

#[test]
fn the_keyboard_reaches_confirm_and_cancel_and_nothing_else_acts_on_the_card() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    // Enter with nothing focused leaves the card alone (Esc goes back a page, as anywhere).
    tap(&mut app, Key::Enter, 1700);
    assert_eq!(runs(&mut app), 0);
    assert!(heard(&mut app, "Nothing changes until you confirm."));
    // Tab to Cancel, Enter: it is dismissed.
    tab_to(&mut app, "cancel#", 1800);
    tap(&mut app, Key::Enter, 1900);
    assert!(!heard(&mut app, "Nothing changes until you confirm."));
    assert_eq!(runs(&mut app), 0);
    // Tab to Confirm, Enter, once the dwell has passed: it runs.
    let mut other = updates_app();
    card_up(&mut other, 1000);
    tab_to(&mut other, "confirm#", 1100);
    tap(&mut other, Key::Enter, 1700);
    assert_eq!(runs(&mut other), 1);
}

const QUEUED: &str = "Added to the queue: Download";

/// How a screen reader is to read the line that says `text`, if it is told of it.
fn announced(app: &mut App, text: &str) -> Option<Live> {
    app.accessibility_tree()
        .nodes
        .iter()
        .find(|(_, n)| n.role() == Role::Status && n.label() == Some(text))
        .and_then(|(_, n)| n.live())
}

#[test]
fn a_queued_job_is_announced_and_the_note_goes_after_its_time() {
    let mut app = updates_app();
    card_up(&mut app, 1000);
    assert_eq!(app.next_deadline(), None);
    click(&mut app, INLINE_CONFIRM, 1600);
    assert_eq!(runs(&mut app), 1);
    see(&mut app, 1700);
    assert_eq!(announced(&mut app, QUEUED), Some(Live::Polite));
    // From the frame the click's own helper presented.
    let until = at(1602) + toast::SHOWN_FOR;
    assert_eq!(app.next_deadline(), Some(until));

    // Another frame does not give it more time.
    see(&mut app, 3000);
    assert_eq!(app.next_deadline(), Some(until));
    assert!(!app.timer(until - at(1)));
    assert!(app.timer(until));
    see(&mut app, 6800);
    assert!(app.shown.toast.is_none());
    assert!(!heard(&mut app, QUEUED));
    assert_eq!(app.next_deadline(), None);
    assert!(!app.stale());
}

#[test]
fn the_queued_note_waits_while_anything_is_over_the_page() {
    let mut app = hold_screen();
    app.toasts.push(JobId::new("1"), QUEUED.to_owned());
    see(&mut app, 2000);
    assert!(app.shown.toast.is_none());
    assert_eq!(app.next_deadline(), None, "its time has not started");

    escape(&mut app, 2100);
    see(&mut app, 2200);
    assert!(app.shown.toast.is_some());
    assert_eq!(app.next_deadline(), Some(at(7102)));

    super::commands::ctrl_k(&mut app, 2300);
    assert!(app.shown.popup.is_some() && app.shown.toast.is_none());
    assert_eq!(app.next_deadline(), None, "hidden");
    assert!(!app.timer(at(20_000)));
    // Back with all of its time.
    escape(&mut app, 20_000);
    assert!(app.shown.toast.is_some());
    assert_eq!(app.next_deadline(), Some(at(20_002) + toast::SHOWN_FOR));
}

/// The lines of the note on the display.
fn noted(app: &App) -> usize {
    let toast = app.shown.toast.as_ref().expect("the note");
    let tree = toast.tree();
    tree.iter()
        .filter(|&id| tree.key(id).is_some_and(|k| k.starts_with("toast/job/")))
        .count()
}

#[test]
fn another_job_joins_the_note_and_starts_its_time_over() {
    let mut app = app();
    app.toasts.push(JobId::new("1"), "one".to_owned());
    see(&mut app, 2000);
    assert_eq!(app.next_deadline(), Some(at(2000) + toast::SHOWN_FOR));
    app.toasts.push(JobId::new("2"), "two".to_owned());
    see(&mut app, 4000);
    assert_eq!(app.next_deadline(), Some(at(4000) + toast::SHOWN_FOR));
    assert_eq!(noted(&app), 2);
    let layers = app.shown.layers();
    let overlays = layers.iter().filter(|l| l.kind == LayerKind::Overlay);
    assert_eq!(overlays.count(), 1);
}

#[test]
fn only_the_jobs_the_note_names_are_announced() {
    let mut app = app();
    for i in 1..=5 {
        app.toasts
            .push(JobId::new(i.to_string()), format!("job {i}"));
    }
    see(&mut app, 2000);
    assert_eq!(noted(&app), 3);
    for i in 3..=5 {
        let line = format!("job {i}");
        assert_eq!(announced(&mut app, &line), Some(Live::Polite));
    }
    let more = "2 more added to the queue";
    assert!(heard(&mut app, more), "it can still be read");
    let tree = app.accessibility_tree();
    let live = tree.nodes.iter().filter(|(_, n)| n.live().is_some());
    assert_eq!(live.count(), 3);
}

#[test]
fn a_card_the_queued_note_covers_is_unarmed_until_it_goes() {
    let mut app = tall_card_app();
    card_up(&mut app, 1000);
    // A narrow window that ends just under the card, where the note goes.
    let narrow = (1000.0, SIZE.1);
    see_at(&mut app, narrow, 1050);
    let screen = app.shown.screen.as_ref().expect("a screen");
    let card = screen.laid.rect(screen.plans[0].node).expect("the card");
    let size = (narrow.0, card.y1.ceil() as f32 + 20.0);
    see_at(&mut app, size, 1100);
    see_at(&mut app, size, 1200);
    assert_eq!(app.inline.seen_count(), 1, "{size:?}");

    // Confirm is focused by keyboard, in the same window, so the card stays presented.
    let on_confirm = |app: &mut App| focused(app).is_some_and(|key| key.contains("/confirm"));
    for i in 0..80 {
        if on_confirm(&mut app) {
            break;
        }
        key_down(&mut app, Key::Tab, 1210 + 3 * i);
        app.input(Input::KeyUp { key: Key::Tab }, at(1211 + 3 * i));
        see_at(&mut app, size, 1212 + 3 * i);
    }
    assert!(on_confirm(&mut app));
    assert_eq!(app.inline.seen_count(), 1);

    // Space acts on its release, which no layer over the card can swallow: a press that
    // begins with the card in sight and ends after the note has come.
    key_down(&mut app, Key::Space, 1800);
    app.toasts.push(JobId::new("1"), QUEUED.to_owned());
    see_at(&mut app, size, 1850);
    assert!(on_confirm(&mut app));
    app.input(Input::KeyUp { key: Key::Space }, at(1900));
    see_at(&mut app, size, 1901);
    assert_eq!(runs(&mut app), 0, "released on the covered card");
    // And a whole press made while it is covered.
    key_down(&mut app, Key::Enter, 2500);
    app.input(Input::KeyUp { key: Key::Enter }, at(2501));
    see_at(&mut app, size, 2502);
    assert_eq!(runs(&mut app), 0, "pressed on the covered card");
    let toast = app.shown.toast.as_ref().expect("the note");
    assert!(toast.covers(card), "{:?} {card:?}", toast.area());
    assert_eq!(app.inline.seen_count(), 0);

    assert!(app.timer(at(1850) + toast::SHOWN_FOR));
    see_at(&mut app, size, 6860);
    assert_eq!(app.inline.seen_count(), 1);
    let confirm = bounds(&mut app, Role::Button, INLINE_CONFIRM);
    down(&mut app, confirm, 6900);
    up(&mut app, confirm, 6901);
    see_at(&mut app, size, 6902);
    assert_eq!(runs(&mut app), 0, "a new dwell");
    down(&mut app, confirm, 7500);
    up(&mut app, confirm, 7501);
    see_at(&mut app, size, 7502);
    assert_eq!(runs(&mut app), 1);
}

// ---- the one Update action of a game page ----

/// The names of the buttons that update the game, as assistive technology is told them.
/// "Updates" in the navigation and the "Switch to build" rows are other things.
fn update_buttons(app: &mut App) -> Vec<String> {
    app.accessibility_tree()
        .nodes
        .iter()
        .filter(|(_, n)| n.role() == Role::Button)
        .filter_map(|(_, n)| n.label())
        .filter(|label| label.starts_with("Update "))
        .map(str::to_owned)
        .collect()
}

/// The texts of the page that name version `to` or say the status word, outside the
/// tables, whose build rows keep their versions.
fn update_texts(app: &App, to: &str) -> Vec<String> {
    let tree = &app.shown.screen.as_ref().expect("a screen").tree;
    tree.iter()
        .filter(|&id| {
            !std::iter::successors(Some(id), |&i| tree.parent(i)).any(|i| {
                tree.get(i)
                    .is_some_and(|n| n.a11y.role == gogo_ui_ir::Role::Table)
            })
        })
        .filter_map(|id| match &tree.get(id)?.kind {
            gogo_ui_ir::Kind::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .filter(|text| text.contains(to) || text.to_lowercase().contains("update available"))
        .collect()
}

/// The version the fictional game updates to.
const TO: &str = "1.1.0";

#[test]
fn a_game_page_has_one_update_action_on_every_tab_of_every_built_in_skin() {
    let tabs = [
        "overview",
        "builds",
        "dlc",
        "saves",
        "snapshots",
        "setup",
        "files",
    ];
    for skin in ["default", "instrument", "slab"] {
        for tab in tabs {
            let mut app = app().with_skins(None, Some(skin));
            assert_eq!(app.on_screen, skin);
            assert_eq!(app.data.location().route, "game");
            app.set_ui("tab", Value::str(tab));
            card_up(&mut app, 1000);

            let buttons = update_buttons(&mut app);
            // The name holds the button's visible words (WCAG 2.5.3).
            let name = match skin {
                "default" => "Update to 1.1.0: Example Quest",
                _ => "Update Example Quest",
            };
            assert_eq!(buttons, [name], "{skin}, {tab}");
            let said = update_texts(&app, TO);
            assert_eq!(said.len(), 1, "{skin}, {tab}: {said:?}");
            // No card on the page plans the update by itself or has its own confirm.
            assert_eq!(plans(&mut app), 0, "{skin}, {tab}");
            assert!(
                !heard(&mut app, "Nothing changes until you confirm."),
                "{skin}, {tab}"
            );

            // The button leads to the plan card dialog, and only that runs it.
            click(&mut app, &buttons[0], 1100);
            card_up(&mut app, 1200);
            assert_eq!(screen(&app), "card", "{skin}, {tab}");
            assert_eq!(app.data.backend().planned, ["game.update"], "{skin}, {tab}");
            assert_eq!(runs(&mut app), 0, "{skin}, {tab}");
            click(&mut app, "Do", 2000);
            assert_eq!(runs(&mut app), 1, "{skin}, {tab}");
        }
    }
}

/// The game the page shows, with an update stopped in `state`.
fn stop_update(app: &mut App, state: &str) {
    let backend = app.data.backend();
    let (key, slot) = backend
        .subscriptions
        .iter()
        .find(|(k, _)| k.name() == "game")
        .expect("watched");
    let mut value = app.data.value_of(key).expect("a value");
    let Value::Map(fields) = &mut value else {
        panic!("not a game: {value:?}");
    };
    fields.insert("update_state".to_owned(), Value::str(state));
    slot.set(value);
    app.data.pump();
}

#[test]
fn a_stopped_update_leaves_only_its_own_card_in_every_built_in_skin() {
    let states: [(&str, &[&str]); 2] = [
        ("download_stopped", &["Continue update"]),
        ("half_laid", &["Finish update", "Undo update"]),
    ];
    for skin in ["default", "instrument", "slab"] {
        for (state, actions) in states {
            let mut app = app().with_skins(None, Some(skin));
            see(&mut app, 900);
            assert_eq!(update_buttons(&mut app).len(), 1, "{skin}");
            stop_update(&mut app, state);
            card_up(&mut app, 1000);

            let buttons = update_buttons(&mut app);
            assert!(buttons.is_empty(), "{skin}, {state}: {buttons:?}");
            let said = update_texts(&app, TO);
            assert!(said.is_empty(), "{skin}, {state}: {said:?}");
            for action in actions {
                // Panics if the card's button is not there.
                bounds(&mut app, Role::Button, action);
            }
        }
    }
}
