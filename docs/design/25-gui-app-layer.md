# 25 — Desktop GUI: the app layer (#520)

Status: **accepted** (2026-11-25). The model (`gogo-gui-model`, PR D1 in design 24 §8) is
built, and so is per-job cancellation in core (PR D2, §5). The core adapter is built in part
(§7, "As built").
This doc covers how the GUI talks to `gogo-core`: threads, the `Backend` seam, how live
data reaches a skin without flooding it, the safety flow, and long-running jobs. The crates are in design 24 §2. The
contract the model implements (sources, actions, kinds, tiers, invariants) is
design 26, and the skin format design 27 (both added in #557).

## 1. Threads and runtime

```mermaid
flowchart LR
  subgraph main["main thread (winit)"]
    shell["gogo-ui-shell<br/>input · layout · scene · render"]
    model["gogo-gui-model<br/>sources · safety flow · jobs"]
  end
  subgraph rt["tokio runtime (gogo-gui)"]
    adapter["CoreBackend<br/>adapter tasks"]
    core["gogo-core<br/>engine · pipelines"]
  end
  shell -- "Intent" --> model
  model -- "Backend calls" --> adapter
  adapter --> core
  core -- "ProgressEvent / results" --> adapter
  adapter -- "slot writes + wake" --> model
```

1. **winit owns the main thread.** macOS requires it, and winit 0.30 wants it everywhere.
   - Input, binding, layout, scene building and rendering run there.
   - So does the model's state, so the model needs no locks of its own beyond the slots (§3).
2. **`gogo-gui` starts a tokio multi-thread runtime before the event loop.** The features
   are the workspace's (`rt-multi-thread`, `macros`, `signal`, `fs`, `io-util`, `time`) plus `sync` (for
   `watch` and `oneshot`). gogo-core's async APIs run there unchanged.
3. **Synchronous pipelines run under `tokio::task::spawn_blocking`.** They don't share
   one callback type; the adapter maps each into the job's slot (§3):

   | Pipeline | Callback | Adapter |
   |---|---|---|
   | `linuxapp::build::{plan, execute}`, `macapp::{plan, execute}`, `linuxapp::setup::*`, `linuxapp::snapshots::{before_change, protect}` | `emit: &mut dyn FnMut(&ProgressEvent)` | the same fold as the broadcast events, including the `Work*` step events |
   | `linuxapp::convert` (subvolume conversion) | `emit: &mut dyn FnMut(ConvertProgress)` (`Copying`/`Verifying {done, total}`) | one step with a byte fraction |
   | `macapp::relocate::move_game` | `emit: &mut dyn FnMut(&MoveEvent)` (`Copying`/`Verifying {done, total}`) | one step with a byte fraction |
   | `linuxapp::snapshots::make_dir` | `warn: &mut dyn FnMut(String)` | a warning line on the job |
   | `linuxapp::doctor::doctor` | none: returns a `Report` | no progress; the job shows a busy step until it returns |
4. **`gogo-gui-model` has no runtime.** `Backend` methods are synchronous and return
   at once. `CoreBackend` in the binary does the spawning. The model and the safety flow
   are tested with plain `#[test]`s and a `FakeBackend`.

## 2. The `Backend` seam

`Backend` is the only thing the model knows about an engine. It's shaped after the contract,
not after gogo-core:

```rust
pub trait Backend {
    /// Start feeding a source; values arrive through the slot (§3).
    fn subscribe(&mut self, key: &SourceKey, slot: Slot) -> Subscription;
    /// A route has come on screen (`nav.go`, `nav.back`).
    fn opened(&mut self, route: &str) {}
    /// The settings that gate actions, as they are now.
    fn gates(&self) -> Gates;
    fn rate_limit(&self) -> Option<u64>;
    /// Pure planning: computes, changes nothing (design 26 §4). The plan arrives later.
    fn plan(&mut self, call: &Call, answer: Option<&PromptAnswer>, reply: PlanReply);
    /// What a `prompt` action asks.
    fn prompt_for(&mut self, call: &Call) -> Result<PromptSpec, ErrorView>;
    /// Run an immediate action, or a confirmed plan, adding a job for what reports back.
    fn run(&mut self, run: Run, jobs: &mut Jobs<'_>) -> Result<(), ErrorView>;
}

/// Given with each job; `cancel`, `pause`, `resume` and `retry` act on that job alone.
pub trait JobControl: Send { /* … */ }
```

- **`Call` and `Run`.** `Call` is the model's own checked form of an action call. A `Run`
  can only be made by the safety flow, so nothing else reaches `Backend::run`.
- **`Planned`** is the `Plan` the card shows, its `PlanFacts`, a digest of the inputs it
  was computed from, and an opaque handle. A `Run` carries the handle, and the backend
  runs that plan without planning again.
- **`PlanFacts::changes`** means there is something to show on a plan card. A setting the
  user just picked is not a change by itself.

- **`CoreBackend`** maps each source to gogo-core reads:
  - `library` → `gog::library::list_games` plus `state` records;
  - `game(id)` → catalog plus state;
  - `queue` → the job table.

  Each `plan` action maps to the core's pure `plan()` function. That pattern already exists:
  `engine::plan`, `linuxapp::build::plan` ("downloads nothing"), `cloud::status::plan`.
  Running a plan maps to the matching `execute()`.
- **`FakeBackend`** (in `gogo-gui-model`, behind the `fake` feature) answers what a test
  scripts and records what it is asked. It is not in the testkit, which is dev-only
  (design 24 §2.1), so `gogo-gui --render-png` and skin dev mode (§8) can use it too.
  `FakeBackend::with_fixture()` answers sources with the fictional data of its `fixture`
  module (cover art included), which the testkit's `FixtureScope` shares.

## 3. Sources, coalescing and wakeups

**Rule: a producer overwrites; it never queues.** In the prototype, lavapipe frames fell
seconds behind a 10 Hz progress feed because every update queued a frame (design 24 §6).

- **One slot per source key.** A source key is a source name plus its parameters
  (`game(<id>)`). The slot is a latest-value cell: a value and a generation counter.
  Writers replace the value and bump the generation.
- **At most one wake per frame.** Each write sets a shared `AtomicBool dirty`, and only on
  the false → true edge calls `EventLoopProxy::send_event(Wake)`. The main thread clears the
  flag, reads every slot whose generation moved, re-binds the affected routes and draws
  once.
- **Only a changed value counts.** A slot written with the value it already had wakes the
  main thread, which then draws nothing (design 28 §6).
- **Frame pacing is the shell's.** Changes that only touch progress are drawn at most
  10 times a second per source (design 26 §3.4). Input-driven changes are drawn at once.
- **Download progress** comes from one adapter task per job. The two download lanes
  report differently:
  - **Offline installers** (`engine::execute`) broadcast `ProgressEvent`s on `ctx.events`.
    The task subscribes and folds them into a `Job` value: bytes, total, rate, ETA, files
    and steps.
  - **Depot downloads** (`gog::depot::run`) send `DepotEvent`s (`gog/depot.rs`) on an
    `mpsc::UnboundedSender` the caller passes in. The task owns the receiver and folds them
    into the same `Job` shape. An unbounded channel queues, so the fold must keep up; it
    only updates numbers, and the slot write keeps only the newest value.
  - It writes the job's slot after each event.
  - On `RecvError::Lagged` it carries on. `ChunkDone.file_bytes` is cumulative (01 §4), so
    any later event re-syncs it.
  - Rate and ETA are smoothed over a short window in the adapter. Skins get numbers, never
    pre-formatted strings.
- **One timed wait.** Slots wake the loop; time does not. Where something must end on its
  own, the app gives the shell a deadline (`ShellApp::next_deadline`), and the loop sleeps
  until then and calls `ShellApp::timer`. Without a deadline it sleeps until something
  happens, so idle still draws nothing. The shell also tells the app when the window
  system says nothing of the window can be seen (`ShellApp::occluded`; not on Wayland).
- **Re-binding cost.** Templates are parsed once at load (design 27 §9), so a re-bind only
  evaluates. If that ever shows up in a profile, progress nodes are marked in the IR
  (design 27 §5.6) and can be patched without a full bind.
- **How the app binds.** To draw the window it calls `bind_with_fallback("shell", …)` on
  the active skin with a `Binding`:
  - `scope`: the model's read side, an `expr::Scope` that `gogo-gui` wraps round the model
    (the model can't see `gogo-skin`) and that answers the sources
    (`game($id)`, `queue.summary`, `route`, …), the route's parameters (`$id`) and `now`
    from the slots above. The binder adds its own variables, the `ui` source and the
    tokens, and asks the scope for the rest;
  - `ui`: the active skin's `UiState`, which the model restores from disk (§9) and changes
    only on `ui.set` from user input;
  - `mode`: the token set to draw with;
  - `default`: the default skin and its own `UiState`, for fallback and for `use default`.

  What it gets back is a `Bound`: the tree for the engine, an `ActionTable` the shell
  reads when the engine reports an `ActionRef` (the spec, and each argument evaluated; an
  argument that reads a toggle's `on` or a select's `value` is a `PendingArg` the model
  evaluates with the input), the app widgets to fill in, and the routes that fell back.

## 4. The safety flow

The safety flow lives in `gogo-gui-model` (`SafetyFlow`), between the dispatcher and the
backend.

- A skin's only way to cause anything is an `Intent::Invoke` (the control, its
  `ActionRef`, the control's input and an `InputProvenance`).
- `gogo-ui-interact` creates one only for a real pointer, key or AccessKit activation on a
  node whose binding names the action. It creates at most one per input event (S4). See
  "Input" below.
- `gogo-gui` turns it into the model's `Invocation` and `InputEvent`. The model takes each
  event once, checks the action and every argument against `gogo-contract` again, and goes
  through the states below.
- **Which actions are planned:** every planning or prompt kind, the actions whose
  escalation depends on the plan (`runner.set_runtime`, `runner.set_galaxy`,
  `snapshot.set_auto`), and anything not on the model's short list of immediate, safe
  actions that run directly.
- App-owned widgets are built as IR by the app, not by the skin. They are styled by the
  skin's tokens and part styles, and drawn on top of the skin's tree (S7).

```mermaid
stateDiagram-v2
  [*] --> Idle
  Idle --> Running: immediate (safe)
  Idle --> Gated: tier gated, setting off
  Gated --> Idle: error shown
  Idle --> Planning: kind plan / job-with-plan
  Planning --> PlanCard: plan ready
  Planning --> Error: plan refused
  PlanCard --> StrongConfirm: confirm, tier destructive
  PlanCard --> Idle: cancel / Esc (S8)
  StrongConfirm --> Idle: cancel (default)
  Idle --> Prompt: kind prompt
  Prompt --> Planning: answer
  Prompt --> Running: answer, and nothing to show
  Prompt --> Idle: cancel
  Planning --> Idle: cancel, or nothing to do
  PlanCard --> Planning: confirmed, so plan again
  StrongConfirm --> Planning: confirmed, so plan again
  Planning --> Running: confirmed plan unchanged
  Planning --> PlanCard: confirmed plan changed
  Running --> Prompt: core asks (PromptFn / Decide)
  Running --> Error: Refused / failed (S9)
  Running --> Idle: done / cancelled
  Error --> Idle: dismissed
```

| Invariant (design 26 §7) | Enforced in | Proven by |
|---|---|---|
| S4 actions only from input | `gogo-ui-interact` creates provenance; the model takes each input event once | interact test: load, hover, focus and timers fire nothing; model test: one action per event |
| S5 every plan shows first | `SafetyFlow` runs a plan only on `confirm`, which the shell calls from the app-drawn (`DrawnBy::App`) control; an `Invocation` can't express it | model tests: a skin button leads to `PlanCard`, never `Running`; a confirmation can't be skipped, replayed or aimed at another plan |
| S6 strong confirmation | `StrongConfirm` state; the default answer is no | model test per destructive action |
| S8 cancel always there | every dialog state has a cancel edge that changes nothing | model test: cancel from each state leaves the backend untouched |
| S9 uniform errors | every `Refused`/failure becomes an `ErrorView` in the app's `error` widget | model test |
| S19 global keys | `gogo-ui-interact` routes the palette key, Esc and the plan card's Enter before any skin shortcut; the model's `dismiss` and `enter` consult no skin, and the palette lists only the app's own entries | interact test; model test; app test |
| S21 settings can't weaken the flow | `Call::check` refuses a key that isn't skin-settable; gates are read from the backend at invoke, after planning, at confirm, and on resume and retry | model tests |
| S1, S2, S5, S14, S21 again at bind | the binder (`gogo-skin`): a masked value is never an action argument and reads as its mask, a part that can't be hidden isn't, every control has a non-empty accessible name once its text is known, a `settings.set` key is on the skin-settable list | binding tests over the fixture scope, with the invariant named |
| S22 input reaches only what is seen | `gogo-ui-interact`: hit-testing the clipped frame, the seen rule for keys and shortcuts, a scroll cancelling presses | interaction tests over scrolled frames |
| S1–S3 nothing secret or path-like in sources or args | `CoreBackend` builds sources from typed views; action params have no path/URL/shell types | S1 test over a fixture account with known secret strings |

### Input (`gogo-ui-interact`)

The shell feeds platform-neutral input and the layers on screen (the page, then dialogs and
toasts, each a tree and its layout); intents come out. The crate knows no gogo concept: an
app control is told apart by its `DrawnBy::App` part and tree key.

- **Provenance.** Pointer, key and AccessKit input share one counter. A press gets its
  number and time when it goes down, even if it acts on release. `InputProvenance` can only
  be made by the crate and can't be copied. The shell reports a drawn screen with the
  latest number.
- **Repeat.** A repeating key gets no number and activates nothing; it only moves focus. A
  key already down counts as repeating whether or not the platform says so. The shell does
  not forward key events the platform synthesizes on a focus change.
- **Activation.** A pointer press acts on release over the same control, Enter on the way
  down, Space on release. A press whose control changed in between (layer, key, what the
  action does, on/off state) does nothing: rows of a repeat are keyed by index, so a
  reordered list must not move a press to another game. For that the app gives each layer
  a value per action that changes when the call does, for every action; without one,
  nothing pressed on that control outlives a rebuild. A late accessibility request for a
  control that has changed is dropped the same way.
- **Global keys (S19).** Esc is a dismiss intent; Ctrl K (Cmd K on macOS) is the palette;
  neither repeats. Under a dialog a focused control takes Enter, so Enter on Cancel
  cancels; with nothing focused, Enter is the plan card's confirm. The app starts a plan
  card on nothing, and a destructive confirmation or a prompt on Cancel (the default
  answer is no).
  F12 is the skin dev mode's inspector (§8): in every run it is the app's, and like Esc
  it cancels a press under way; outside dev mode nothing else comes of it.
- **Skin shortcuts** (`key=`) work on the page only, never under a dialog, in a text field
  or on repeat. Esc, Enter, Space, Tab and the palette key are never a skin's. The first in
  document order wins.
- **Focus.** Tab walks document order over the layers that take input; the topmost dialog
  traps focus and pointer, and while it is up only it takes input: what is drawn over it
  is shown but can't be reached, and a click on it goes nowhere. Left and Right move among the tabs of a tab list without
  activating; there is no other arrow navigation. The ring shows after the keyboard or a
  screen reader moved focus, not after a click. A route starts on nothing; a rebuild keeps
  focus by key, else the nearest earlier control; closing a dialog gives focus back.
- **Popups.** A menu, a select's list and the palette are popup layers. While one is up
  and no dialog is, only the top one takes input and is exposed to assistive technology; a
  dialog anywhere in the stack wins over it. A press outside it, on nothing or on its
  root's empty area, is a dismiss intent and presses nothing else. Esc is the same intent.
  Up and Down walk menu items and list options, stopping at the ends; in a text field over
  a list they move the app's highlight, and Enter activates the highlighted row, checked
  like any press. Focus returns to the opener when a popup closes.
- **Menus and selects.** Activating a skin `menu` button or `select` asks the app to open
  its popup; it runs no action.
- **Holds.** A hold control is held while the key is down, or the pointer is down and on
  it (also when the control moves or is covered), and never activates. A screen reader has only a discrete activation, so it takes two: the first
  arms the control, which says so; a second one at least 500 ms and at most 10 s later
  starts the 1 s hold, which completes unless it is cancelled (Esc, a focus move including
  to Cancel, any other key or button, the window losing input, the control or the dialog
  changing). The second activation is the press the model checks.
- **Scrolling.** Interaction owns the offset of each scroll container; the app lays the
  next frame out with them, and layout clamps them. Input is tested against the frame on
  the display, so an offset counts for input only once it is seen.
  - The **wheel** moves the innermost container under the pointer that can still move
    that way. A **scrollbar** thumb drags, and a press beside it turns a page.
  - **PageUp, PageDown, Home, End, Up and Down** move the containers of the focused
    control, else the page's largest one. A focused text field keeps them.
  - A **focus move** by key or screen reader brings the control into view; a pointer
    press scrolls nothing.
  - None of these is a press: they take no input number and run no action. Under a
    dialog or alert the page doesn't move.
  - **Input reaches only what is seen** (design 26 §7 S22). What is scrolled out of sight
    is clipped, so the pointer can't hit it. A scroll cancels a pending press, hold or
    arm inside the container, even when the control stays under the pointer. A control is
    *seen* when its centre is in view, and an app-drawn one only when all of it is.
    Enter or Space on a focused control that isn't seen brings it back and does nothing
    else; a running hold ends; a `key=` shortcut doesn't fire. An app overlay is not a
    scroll container: what it covers still counts as seen, because it takes no pointer
    input, leaves every covered guarded control (plan-card confirm, consent switch, Reveal)
    unarmed until it goes, is never drawn over a hold (they live in dialogs), and goes by
    itself (the queued-job note; S22 lists the checks and the conditions any other overlay
    must meet).
  - A **screen reader** can activate what it read even out of sight, which brings it into
    view; a hold control it first only brings into view, and arms once seen.
  - Offsets last for the session, per route and parameters for what holds the `outlet`
    or sits in it.
  - **Virtualised lists** (design 27 §5.4): the app binds each with the rows the last
    layout showed, checks them against the new one and binds again after a jump. Tab
    stops before items that aren't bound and scrolls on; the next press goes further.
- **Setting a text field** through AccessKit (its value, its selection or the selected
  text) is not a press and answers nothing.
- **Text fields** the app draws take input only while focused, as edit intents: the
  platform's text for the key (case kept, dead keys composed, nothing under Ctrl or Meta),
  motion by character, word and line end with Shift to select, Backspace and Delete (a
  word with Ctrl, Option on macOS), select all, undo and redo, and click, double click
  (word), triple click (all), Shift click and drag. Cmd Left and Right are the line ends
  on macOS. None is a press. **Copy and cut are presses** (only a real, non-repeating key
  writes the clipboard; no dwell); paste keeps its dwell rule. Up and Down are left alone.
  Enter and Space never activate a field. On a layout whose letters are not Latin, the
  A, C, V, X, Y and Z keys are read by their place while Ctrl or Meta is held.
- **Input methods.** One is allowed only while a field has focus, and its candidate window
  is placed at the caret. A composition is shown underlined and is not part of the text:
  a confirmation sees only what was committed. While composing, keys do nothing in the
  app (Esc and Enter included); a pointer press, a focus move or an edit by assistive
  technology drops the composition. A commit is not a press.
- **The field itself** is one line with a solid caret, which moves its text left as far as
  needed. Undo is per screen, up to 100 steps, typing a word at a time. A secret never
  goes into a field: the sign-in dialog stays paste only, with nothing to copy or undo.
- **Screen readers (`gogo-ui-a11y`).** The AccessKit tree comes from the same layers.
  Click, focus, set-value and text-selection requests become interact input, so they are
  numbered and checked like any press. Under a dialog only the dialog is exposed, as a
  modal dialog or alert named by its root, which also has focus while no control does. A scroll container is a scroll view that clips its
  children and says where it is; it takes scroll up, down and to an offset, and everything
  inside it takes scroll into view. A
  node's id covers what its action does, so a late request for a control that has since
  changed reaches nothing, even before the next tree update. A hold control's description
  says how to confirm.

### Answers

- **What an answer needs.** Each screen has a new ticket, and the shell reports when it
  has drawn it, with the time on a monotonic clock. A `Press` answers it only if all of
  these hold, so a double click or a repeating Enter can't confirm a plan that appeared
  between its two halves:
  - it **began** after the screen was presented (the shell numbers a press when it goes
    down, not when it is released), and after every input the model has already used;
  - it is not a key repeat;
  - the screen had been up for at least 500 ms when it began.

  This covers every screen that is answered: plan cards (modal and inline), the strong
  confirmation and prompts. Cancel and Esc need none of it, except on an **error alert**:
  closing one (Close, Esc, Enter on Close, Try again) takes the same press. An error can appear
  between the two halves of a double Enter or Esc (a confirmation that is then refused, an
  error queued behind a dialog), and the second half would dismiss it unread (S9).
- **The plan the user confirmed is the plan that runs.** Confirming (after the strong
  confirmation, if the tier asks for one) re-plans and compares the plan, its facts, tier
  and input digest. Any difference shows the new plan, which needs confirming again; an
  empty plan runs nothing. A `plan.preview` placed inline by a skin is read-only until
  confirmed the same way.
- **Strong confirmation.** Removing, moving, updating, DLC removal and snapshot actions on
  one game ask for its title to be typed; other destructive actions, and a plan without a
  title, ask for a 1 s hold. Enter on a destructive plan card only moves on to it. The
  typed title must match exactly once outer spaces are trimmed, with no case folding and
  no Unicode normalisation: a title that can't be typed as stored can't be confirmed,
  which fails closed, and cancel is always there.
- **One screen at a time.** Behind a dialog or an error, skins can only pause or cancel a
  job; anything else is ignored before it is even checked, so a skin can't queue up errors.
  An error identical to the one before it is not repeated. A job's questions wait their
  turn, in the order they were asked, and so do later errors.
- **Nothing runs without a card unless it is safe.** A path that would run with no plan
  card refuses any tier but safe.
- **Batches.** For `updates.apply_all` the plan's facts are the OR over its games, so one
  game that loses DLC or downgrades makes the batch destructive.
- **Previews are bounded.** The model keeps 16 and waits for at most 4 plans at once. It
  never drops a preview that is still planning or was asked for since the frame before;
  past the limit a new one is refused, so a page with too many doesn't plan them all on
  every frame.
- **Prompts from core pipelines.**
  - The core asks through `PromptFn` (`macapp::prompt`) and the cloud-save `Decide` trait.
  - `CoreBackend` implements both. It blocks the worker thread on a `oneshot`, and the model
    enters `Prompt`.
  - The prompt is drawn with the same app-owned `prompt`/`picker`/`saves-conflicts`
    widgets as a skin-started prompt.
  - Cancel answers `None` or `Confirm::No`, and the pipeline stops without changes (S8).
  - **Linux build and set-up ask before the confirm** (PR F4, #537). The core pipelines
    store each answer as soon as they get it, so the GUI doesn't ask through them:
    `linuxapp::preview` asks the same questions in the same order and writes nothing. The
    answers stay in memory until the user confirms, then go to the pipeline.
- **Planning can ask.** A backend that can't plan without an answer replies with a
  question instead of a plan (`PlanReply::ask`). The app asks it, then plans the same call
  again with every answer so far; the check after a confirmation reuses them. Cancel drops
  the request, so nothing may be written or stored before the confirm.
- **Jobs that can't be stopped.** A job can report that it can't be stopped now. The app
  then refuses `job.cancel` and `job.pause` for it, and refuses to close its window with
  its own notice until the step ends.
- **Secret input** (the sign-in code, revealing or editing an env value) stays inside
  depth-A app widgets. The value goes straight to the core and never enters a source or the
  binding scope (S1, S2).

- **The free space is not part of the comparison.** A plan can show how much room there is
  (`Plan.free`). It moves on its own, so a plan that differs only there is still the plan
  the user saw.
- **A job whose plan changed asks on the plan card.** A resumed or retried job plans again
  itself; if the new plan holds anything the confirmed one didn't, the job asks with
  `PromptSpec::Plan`. The model shows it as a plan card with the same present, dwell and
  fresh-press rules, and answers the job's reply from its confirm control or Enter. The job
  holds the plan it showed, so nothing is planned again. Esc, Cancel, `job.cancel` and
  `job.pause` answer with a cancel. The action's gate is checked again at that confirm.
  Jobs that remove data get no such card.

### As built: the safety screens (#614)

Every screen of the safety flow is the app's own modal layer, one per ticket, and the app
cancels none of them: only the user does. Fixed colours (#640).

| Screen | Layer | Shows | Starts on |
|---|---|---|---|
| Planning | dialog | "Working out what to do…", Cancel | nothing |
| Plan card | dialog | title, subject, steps, totals, warnings, whether it can be undone, "Nothing changes until you confirm.", Cancel and the plan's verb; says when the plan changed | nothing |
| Typed confirmation | alert | the plan without "Nothing changes until you confirm.", the title to type, a one-line field; the verb is disabled until the trimmed text is the title | Cancel |
| Hold confirmation | alert | the plan without that line too, a hold button, how far the hold is and its state | Cancel |
| Prompt | dialog | yes or no (No, Yes); one button per choice; a field, headed by what is asked for, and a button that says what answering does or leads to (Save, Create, Next, Continue); the paste-only secret form; per conflicting file the two copies, the picked side filled and ticked, a line saying how many are still to choose, and Apply once all are decided | Cancel |
| Error | alert | the class word, title, message, hint, Close; Try again when the error has a retry | Try again if there is one, else Close |

- **One shape.** Every screen, the inline card included, has a bold heading and its Cancel
  before the button that goes on. A destructive plan that can be undone says "This replaces
  data. It can be undone." in the warning colour instead of "This can be undone."
- **Presented.** `Model::presented` is called from the shell's presented report, so only for
  a frame that reached the display (GPU or CPU), and only for a dialog that shows all of
  itself.
- **Only what is on the display takes input.** A screen the model has that is not presented
  yet takes nothing, Esc included. A wake or a pump that brings up another screen asks for
  a frame even when no source changed.
- **A change in how a screen is drawn makes it a new screen.** When the scale, the window's
  size or the safe area changes under it, its controls may have moved, and when the mode
  changes all of it is redrawn: presses and holds under way are dropped, the model is
  disarmed, and the screen is presented anew, so the dwell starts again.
- **Holds.** Interaction ending a hold on its own (its control moved, was covered or
  changed with a new frame) stops the model's hold. A hold completes only up to the time
  of the frame before the one just presented, so that a release that came during a slow
  frame is heard first.
- **Nothing scrolls.** A long list (steps, options, conflicting files) is paged; warnings,
  totals, the footnote and the buttons are on every page. Confirming does not ask for
  every page to have been turned to. When the rest alone does not fit the window, the
  dialog says to enlarge it, its confirm is disabled and the model is not told it was
  presented.
- **A dialog that can't be built** stays pending: a panel says so, nothing can answer it,
  and Esc cancels it. If the panel can't be built either, an empty layer made at startup
  takes its place, so that Esc still has something to reach.
- **An error too large for the window** starts its wait all the same, so it can be closed.
- **The typed title** can be typed, pasted (first line) or set through AccessKit. A title
  holding characters the user's keyboard can't type needs one of the last two, or can't
  be confirmed.
- **The hold's progress** is a 10 px rounded track with an edge, there before the hold
  starts, so that how far there is to go shows in both modes and nothing moves.
- **Queued jobs** get a note, bottom right: "Added to the queue: what · game", for every
  job the queue lists, gone after 5 s. It has nothing to press, a screen reader is told
  of each new line, and it names the newest three jobs and counts the rest (the count is
  not announced). It is shown only while no dialog, panel or popup is up and no value is
  revealed, so it never hides a question. Its 5 s run from when it is on the display, and
  start over when a new job joins it or it comes back after being hidden. A click on it
  goes nowhere: it never reaches a control of the page the note hides.
- **Not drawn yet:** the toasts for a job that finished or failed, and anything for a
  confirmed plan that turned out empty, which closes without a word (#665).

### As built: the inline plan card (#663)

- **A skin's `plan-card placement="inline"` shows a preview** of the plan its action would
  run, built by the binder under the slot from the skin's part styles, like the env table.
  The app asks the model for the preview of each card the page binds, keeps it while the
  card is on a page, and hands the binder the plan worded as the modal card words it. A
  slot with no plan ready stays empty; a preview that is empty, refused or still being
  planned shows nothing.
- **Drawn lifted (S7).** The card keeps its place in the page's layout, but its frame and
  all under it are drawn and hit after the whole page ("Guarded widgets" below). Nothing
  the skin draws, inside a box or outside it, lies over it.
- **Limits (S7), applied at bind time** because the loader's static checks are not built:
  text of at least 11 px; Confirm and Cancel at least 24 × 24 px; a card at least 280 px
  wide; parts opaque and not offset or taken out of the flow; no negative margin or drop
  shadow; at least 6 px between the buttons, so one's focus ring stays off the other; card
  text that wraps in full (no line limit, no negative tracking, a line height
  of at least 1, no fixed height); and the limits every guarded part has (below). Text
  must be opaque and at 4.5:1 against every colour that can be under it. A card with text
  that is not, or with nothing known under a clear frame, is drawn black on white as a
  whole. The focus look of Confirm and Cancel is the control's own look with a ring of at
  least 2 px, so a focused control is as visible as it was. A badge the plan calls for
  ("Destructive") is shown whether or not the skin hid it. A plan of more than 8 steps shows
  no card, so that nobody confirms steps they could not see; the action's own control still
  opens the modal card, which pages them.
- **Presented, dwell and press** are the model's, as for the modal card. The card is
  reported as presented only for a frame in which every node under its slot is plainly
  shown (inside its clips and the window, opaque, not offset), no text is cut off or spills
  out of its box, the topmost thing at the centre and four corners of each of its nodes is
  that node or one under it (the note of a queued job leaves it unarmed), and no lifted
  widget drawn after it reaches over it with what it draws outside its boxes. A card
  that moved, was resized, was covered or went is not presented any more, and takes the full dwell when it
  is again. Confirm is answered by a press that began after the dwell and is not a repeat;
  it plans again and compares, then asks for the strong confirmation if the tier needs it,
  as the modal card does. While any modal screen is up the inline card is ignored.
- **Cancel** dismisses the preview until the data it was planned from changes or the page is
  left. Previews are forgotten when any source but `route`, `ui` and the queue sources
  changes; a route change forgets the dismissed ones.
- **A plan that changes under a card the user was looking at** shows "The plan changed.
  Check it again." on it until a control of it is pressed, and its controls are new ones, so
  focus does not stay on the Confirm of another plan. The card also shows the plan's
  subject. A press is for the plan of the frame it was made on.
- **Keyboard:** only the focused Confirm and Cancel buttons; no page-wide Enter or Esc for
  an inline card.

### Guarded widgets (#1074)

The inline plan card, the `setting-toggle` and the inline env table are app-owned widgets
placed in the page. One mechanism guards all three, against the class of tricks a
skin has, not one trick at a time:

- **Lifted.** The binder marks the widget's root, its `frame`, as lifted (`AppPart::lifted`,
  which a skin can't set). The scene skips a
  lifted subtree where it meets it and draws it after the whole page, inside the clips and
  at the opacity of the nodes above it; layout's hit test takes lifted subtrees last too,
  so a press goes to what is drawn on top. Paint a skin draws outside a box (a later
  sibling's shadow, glow, ring or text bloom, an ancestor's ring, a backdrop) is all under
  it. The press-time check still refuses a control that another lifted widget drawn after
  it reaches over (`inline::Overdraw`, from the scene's `reach`).
- **Its own look held** (`paint_rules`): a guarded part is a plain box (its shape a rectangle,
  a radius of at most 16 px), with no glow, backdrop blur or text bloom, borders and rings of
  at most 4 px, and text of 11 to 24 px and weight 300 or more, with tracking from -0.05 to
  0.3, a stretch of 75 to 125 and a line height of at least 1; these are clamped, not refused.
  The root casts a drop shadow onto the page, of at most 16 px offset and blur and 4 px
  spread. Of the other parts only the env table's buttons (Reveal, Edit, Unset, Add, the row's
  menu) cast one, of at most 4 px offset and blur and 1 px spread, its offset never upward,
  where the names are. Its blur and spread still reach about 5 px up, and further the other
  ways: the bounds keep it slight, they do not keep it inside the button. A control's focus
  look takes its own fill and effects, and in the app's own look nothing of the skin's.
- **Judged against every ground.** Text is judged against every colour that can be under
  it: each fill over what is under it, and that with each effect drawn between the fill and
  the text (noise, scanlines, reflection, inner shadow) at its full strength. Every one of
  those colours must be at 4.5:1 and on the same side of the text, all lighter or all
  darker, since what lies between them (the middle of a gradient, a blur's fade) is drawn
  too. Effects are judged, not removed, so a skin keeps them where its text still reads.
- **Opaque.** The root is filled: with its own fill when that is opaque, else with the
  colour of the page under it (the mean of a gradient's), so no skin paint shows through
  any part of it. Nothing known under a clear root is a look that fails.
- **Failing looks** are the app's own: black on white, for the whole card, the whole
  toggle or the whole env table. A toggle or a table also fails on a part that is not fully
  opaque, is offset, is taken out of its place by `position` or has a negative margin; the
  card holds its parts to that by clamping. (Before #1077 only the failing Reveal of a
  table fell back, and only the Reveal was lifted: a skin could still paint over the names
  beside it, or hide them. So the table is now one guarded widget.) The loader's report
  warns about each, with the part, the
  mode and the check that failed (`plan_card_look_fallback`, `toggle_look_fallback`,
  `env_table_look_fallback`; the popup's is `popup_look_fallback`). At load it binds each
  route that places one of them (itself or through a component), in each mode, once per
  section of the route with every `section` variable set to it, with stand-in data (every
  source blank, one secret and one plain env variable, a stand-in plan for every card).
  The work grows with the routes, sections and modes, never with the skin's variables.
  What only the app's data would show is not judged there; the app still falls back on
  its own data.

### As built: the env table (#745)

- The binder builds the table under the widget's slot from `game.env(game)`, so the app,
  the testkit and `--render-png` draw the same one. It is the first inline app widget.
- A row is two lines, for the narrow column the built-in skins put it in: the name and the
  source with what it replaces, in the `fmt.label` words, then the value or a mask and the controls. A secret
  value never reaches the app, so there is nothing to show but the mask, which AccessKit
  reads as "hidden value". Names and values are never capitalised by a style, and each is
  one line, cut with `…`.
- With no rows it says "No variables set"; with no list to read, "Nothing to show". Off
  Linux and for a Mac build no rows say "Nothing to show" too: a Mac app's launcher
  always sets some, so none means that they aren't known.
- Its controls are the app's own: Edit on every row gogo doesn't set itself, Unset on a
  row the user's own layer sets (`own`, from the report's lines of that layer), and Add in the header (`env.edit` without a
  name). Off Linux and for a Mac build it has none of them, nor Reveal: the rows are there
  to read, and a secret stays masked. With `row-actions="menu"` a row's two are
  behind one button that opens the app's menu. The binder enters each call in the action
  table beside the skin's own, so a press is checked and identified the same way.
- **The table is a guarded widget** ("Guarded widgets" above): its frame is lifted and its
  look judged as one, every part opaque and in place, every text readable. A look that
  fails is the app's own for the whole table.
- A row with a stray name has no Edit, Unset or Reveal. It shows a line, in the `source`
  part's style, that says why and where it comes from, and Remove (in the `unset` part's
  place, so a skin's style and the table's guard apply as they do to Unset) when the user's
  own layer sets it.
- **Reveal** (`env.reveal`) is on each masked row. A value must never be asked for, or
  shown, beside a name that is not its own, so a press reveals nothing, and a value shown
  is masked, unless:
  - the route is the game page's and the table is for the route's game. This is defence in
    depth, not the guarantee: a skin sets the route with its own `nav.go` and writes the
    page's title, so what says whose value is shown is the text in front of it (below);
  - the table is in order: every block of the frame (the header, each row) is inside the
    frame and below the one before, every node of a block is inside the block, and no text
    spills out of its box;
  - the row's name, its value's cell and its Reveal are plainly shown (inside their clips
    and the window, and neither they nor anything above them faded or offset, as it is or
    with the focus on it) with nothing over any of them, the note of a queued job included;
  - a name cut with `…` shows at least 12 of its characters, whatever their size and
    spacing, so it still says which variable it is;
  - no other row's name is drawn the same (two names that differ only past the cut);
  - the Reveal is nearer its own row's name, up and down, than any other row's, so rows
    spread far apart, or set side by side, reveal nothing.

  It is the app's own call, never a
  skin invocation: `Model::reveal` takes the press, `Backend::reveal` reads one variable
  with core's `env_value` off the UI thread, and the answer comes back through a one-shot
  reply as a `Secret`. It is in no source, effect, job, log or error. A failure to read
  says "The value could not be read" and nothing of the settings file. A reply for a row
  that came to say something else is dropped, and so is one nobody waits for.
- The app holds the one revealed value. The table leaves an empty box for it, named "value
  shown on screen" to AccessKit, and the app fills that box and sets `GAME TITLE › NAME =
  value` over it, appended to the display list. It never goes through the tree, a text layout
  or the shaper: `MonoAlphabet` shapes a fixed alphabet one character at a time and places a
  value's glyphs from that table. A character outside it, a control or a direction mark reads
  as `\u{…}`. What leads the value and the value itself wrap anywhere as one text, in at most
  8 lines past those the lead fills from end to end, so the line the lead ends on counts among
  the value's 8; one too long ends in how many characters are left out, within those lines. It
  cannot be selected or copied, and `--render-png` never reveals.
- **The value says whose it is.** The page belongs to the skin: it can read `game.env` and
  draw other names just outside the table's frame, it sets the route with its own `nav.go`,
  and it writes the page's title, so it can put one game's table under another's name. No
  containment of the table and no check of the route stops that. So what stands in front of
  the value is the app's: `GAME TITLE › NAME = `, on the app's own fill, in its own text
  colour and size for the mode, over everything else in the frame. The name is the row's. The
  title comes with the value from the engine that read it, for the same game id: the
  library's, else the set-up record's, never anything a skin says. Both are shown whole,
  wrapping and never cut, so two of them never read the same. No value is shown for a game
  with no title to give, or for a title or a name over 200 characters.
- It masks again 30 s after the frame that first shows it, on Hide and on another Reveal,
  and at once when: any other control is used (so: another route or tab, a dialog, a menu
  or select, the palette), a safety screen or panel appears, the inspector opens, the
  window loses focus, is occluded or is asked to close, the skin reloads or changes, the
  mode, size or scale changes, any of the conditions above on its name, cell, button or
  table order stops holding, or its row is gone or says another source, or `game.env` is read
  again (a secret written again reads as
  the same mask). The value is wiped and its glyphs leave the display list where
  that happens, not at the next frame. The shell looks at the clock every second while a
  value shows, against both the monotonic and the wall clock, so a suspend does not
  extend it; nothing is drawn for that. A value no frame has shown yet is timed from the
  press. `game.env` is read after the app's own writes and when the game page is opened:
  a write by the CLI while the page stays open is not seen, and the value shown stays the
  old one until it masks.
- **What "wiped" covers.** Zeroed when dropped, or before: the `Secret` the app holds,
  the value of each line of core's env report, the glyph ids the app builds from the
  value (the cells and runs of `MonoAlphabet`, and the runs in the app's display list
  that nothing else holds). Glyph ids map one to one back to the characters, so this
  matters as much as the string.
  Not covered, only freed or left where it is: the other copies core makes while it
  builds the report (the parsed settings files, the merged compat entry, the candidates
  for each key, what `launch.conf` applied), which can hold any variable's value; buffers
  a vector left behind when it grew; glyph ids a renderer copied (its encoded scene and
  GPU buffers) or still holds; the renderer's cache of glyph outlines; pixels in surfaces
  and the compositor; and a screenshot.
- **What a skin may do to it.** Nothing of the shown name and value. Of a skin's style, the
  `reveal`, `value` and `masked` parts take only colours, border, radius, box shadows and the
  font, with its size from 11 to 24 px and its tracking bounded. Position, inset, margin,
  size, padding, opacity, offset, shape and the other effects are the app's, so no skin can
  make an unseen Reveal control, a page-wide one, or move the value. The other parts keep
  their layout, within what a guarded widget allows; a layout that puts a name outside its row
  only leaves the Reveals of that table dead.
- Wayland tells a window nothing of being minimised or covered; losing focus masks there.
- A part starts from the app's layout and the page's text, then takes the style
  `env-table.<part>` and the skin's `part`. Unstyled parts therefore stay in the page's
  text colour, on its background. The built-in skins style the parts in both modes.

### As built: the setting toggle (#964)

- `setting-toggle setting="gameplay.report_sessions" placement="inline"` puts one app-only
  setting (design 26 §4.9) on a skin's settings route. The binder builds it under the
  slot: a frame holding the label, the switch and the hint. The words are the app's
  (contract `settings::APP_TOGGLES`), never the skin's, so no skin can reword a privacy
  switch; a skin styles `setting-toggle.<part>` and places the slot. The switch's state is
  the key's value in the `settings` source, said in words beside it too (On, Off);
  without
  that row the widget is left out whole, with no node and no gap (a row whose value is not a
  yes or no says "Not available"). Only a build that can send sessions lists the row (Linux
  today, noosxe/gogo#1200); elsewhere the app also refuses to set the key, which stays valid
  in the settings file. A skin puts its heading around the widget under the same condition. The track is
  pinned as Reveal is: a skin's style paints it, never moves or sizes it. The state comes
  from the app's data alone, never a skin variable, and the loader refuses a `let`,
  `each` or component parameter named `settings` or `app` (`shadows_source`).
- **The switch is the whole line**: the label, the track and the state word, at least
  24 px tall however slim the track looks. Its accessible name is the label, and a press
  on the label turns it.
- **No disguise (S7).** The binder checks the skin's look of the toggle before using it:
  every part fully opaque, not offset, no negative margin; the label and hint
  opaque and at 4.5:1 against the fills under them (a gradient's every stop, all on one
  side of the text), their text raised to at least 11 px; the knob at 3:1 against the track, and the track set apart by its edge or its
  fill at 3:1; and the limits of every guarded part ("Guarded widgets" above). A look that
  fails is dropped for the app's own, and the loader's report warns
  (`toggle_look_fallback`). The toggle is drawn lifted,
  and the app arms the switch only while all of the widget is plainly in sight and nothing
  covers it, as it does the inline plan card.
- **The switch** is an app control, as Reveal is: it has no action in the skin's action
  table. A press on it goes to `Model::set_app_setting`, which checks the key against the
  toggles and hands it to `Backend::set_app_setting`. A skin can't bind
  `settings.set_app` (it is app-only), so a skin's button can't turn reporting on.
- **Turning it on or off** writes the settings file the way `download.limit` does (the
  `config set` writer, keeping the rest of the file). The engine then reads the play sessions at once, with the new
  setting, so the watermarks are set (turned on) or the waiting sessions skipped (turned
  off) before any game starts, and reads `settings` again. Turned on, a send pass follows.
  **Turning it on asks first**, in the app's own dialog (`AppToggle::on_asks`): "Report play
  sessions to GOG?", "gogo will send the time you play each game to your GOG account.
  Sessions played while this was off are never sent. You can turn it off any time.", Cancel
  (the default) and Turn on. The press on the switch only opens it
  (`Model::set_app_setting` shows a prompt of the safety flow, `Asking::Setting`); only its
  Turn on, answered as any screen of the flow is (seen, dwell, a fresh press), calls
  `Backend::set_app_setting(key, true)`. Cancel and Esc write nothing. Turning it off is one
  press, no dialog. The dialog is the consent, because a skin can still make an inline
  switch look like something else in ways the bind-time checks don't see.

### As built: popups (#546)

- A skin `menu` or `select` opens the app's popup by the control, from the items and
  options the binder kept. It is below the control, or above when only that fits, and kept
  inside the window.
- **Its look is the skin's** (#1021). The binder computes the styles `popup`,
  `popup.item`, `popup.item.chosen` and `popup.hint` once per bind per skin (not per
  control) into a `PopupLook`
  (design 26 §5), and the app draws the box, rows, text and focus ring from it. Only paint
  and font reach it: row height, padding, gaps and place are the app's. A skin without a
  `popup` style, or whose look fails S7 as a whole, gets the app's own colours of the mode
  (the account menu, the palette and the inspector always do). The loader's report warns
  with the style and the check that failed, for each mode (`popup_look_fallback`).
- It starts on the menu's first item or the select's current option. Choosing closes it
  and runs the control's call through the same `Model::invoke` as a button, so the same
  checks, plan card and confirmation apply. A press opens, another chooses (S4).
- **A safety screen or a panel always wins.** The page, then the popup, then the panel or
  dialog: a modal ticket or a panel closes the popup, and it does not come back.
- It also closes on Esc, a press outside, a route change, a skin reload, a window resize,
  and when its control is gone or came to list something else.
- Between opening and presentation, and between closing and the next frame, input does
  nothing, but for Esc closing a popup that is opening.
- Popups don't scroll yet: a long list shows a window of rows that follows focus, with a
  button at an end that has more. It stays in the window: where there is no room beside
  the control it covers it.

**The account menu** (#700). `account.menu` opens it on the popup layer; it is the app's
own, and a skin can't style it or add to it.

- **Entries.** Signed in: a row that can't be chosen, "Signed in as <name>" ("Signed in"
  without a name), then "Sign out…" and "Sign out and delete local data…"
  (`account.sign_out` with `purge_state` false and true). The one that deletes local data
  is in the app's danger colour, with a line above it. Signed out: "Sign in"
  (`account.sign_in`). The name is shown on one line, without control or direction
  characters, cut at 40 characters.
- **Choosing** closes it and calls `Model::invoke` with that press, so sign-out shows its
  plan card, with the hold when it deletes local data (S4, S5).
- **Place.** By the control of the page that asked. Asked from anywhere else, as from an
  entry of a skin's menu, it is at the window's top right.
- It opens, takes input, reads out and closes as the other popups do. The app watches the
  `account` source from the start, so the menu has it in a skin that shows no account;
  a change of what it lists closes it.
- **The built-in skins' account row** in the shell is the control that opens it; signed
  out they offer "Sign in" there. Their other sign-out buttons stay.

**The command palette.** Ctrl K (Cmd K on macOS) or a `palette.open` control opens it
over any route; Ctrl K or Esc closes it. Under a safety screen or a panel it does not
open.

- **The app alone builds the entries**, from its own table and the app's data. It reads
  nothing of the skin.
- **Entries:** on a game page, downloading its files, installing it when it is not
  installed, and setting it up (the last two on Linux); refreshing the library; signing in
  when signed out; going to each route that needs no parameter; going to each game of the
  library. Only what the engine can run today, and nothing gated or destructive.
- **Choosing** an entry closes the palette and calls `Model::invoke` with that press, so
  the plan card and confirmation apply as for a button.
- **Search** is case-insensitive over the labels; entries where it starts a word come
  first. The field is the app's own and edits like a dialog's (#544): caret and selection,
  clipboard, undo, input methods and assistive technology. A composition is not searched
  for until it is committed.
- **Keys:** focus stays in the field; Up and Down move the highlight and Enter chooses it.
  A press made before the list it answers was on the display does nothing.
- **Nothing is highlighted with nothing typed**, so Ctrl K then Enter does nothing. Typing
  highlights the first match; Down picks the first row in sight. A list longer than the
  window says how many entries are above and below, and turning to them highlights nothing.
  A line under the list names the keys.
- `palette.open`'s `scope` is not used yet.

## 5. Jobs, progress and cancellation

- **A strong confirmation covers one run.** `job.retry` and `job.resume` of a failed or
  cancelled destructive job are refused: the action is started again and plans afresh. A
  paused job carries on.
- **A restart never hides an end.** `job.retry` and `job.resume` are refused until the
  model has taken the job's current state, so a failure is always reported first (S9).
- **The table is bounded.** It keeps the newest 64 ended jobs; live ones are never dropped.
- **The job table.** `JobTable` in the model holds one entry per long-running action:
  - an id and the action;
  - a state: `queued`, `running`, `paused`, `failed`, `done` or `cancelled`;
  - a progress slot, where a terminal state is final until a resume or retry;
  - a control handle (cancel, pause, resume, retry).

  It feeds the `queue`, `queue.summary` and `job(id)` sources (design 26 §3.4).
- **Steps.** Install pipelines report `WorkStarted/WorkProgress/WorkDone` and their step
  events. These map onto `Job.steps`, drawn by the stock `step-list` component or by a
  skin's own rebuild.
- **Toasts** fire on start, finish and failure only.
- **Per-job cancellation (PR D2, #532).** `ctx.job()` makes a `JobScope`: a child of
  `AppContext.cancel` and an event channel of its own. Cancelling the child stops that job
  alone; cancelling the app token still stops them all.
  - **Installer downloads** run with `engine::execute_job(ctx, &scope, tasks)`. `Done` and
    `Warn` carry no job id, which is why each job has its own channel. `engine::plan` still
    reports on `ctx.events`.
  - **Depot downloads** pass `scope.cancel_token()` to `depot::run`.
  - **DLC add, remove and update** bind it to their `stop` closure, and their fetch closure
    passes it to `depot::fetch_into`.
  - A cancel interrupts network waits, the rate limiter and backoff sleeps, and files not
    yet started leave nothing behind.
  - **Move** takes a token in `MoveOptions::stop`, heeded while the data is copied and
    compared (between files); a stopped move leaves the game where it was.
  - Builds, setup, rollback, runtime installs and cloud saves take no token yet (#652).
  - The CLI calls `execute`, which uses `ctx.cancel` and `ctx.events` as before.
- **What `CoreBackend` must do.**
  - Build one `AppContext` and share it: two would each save their own copy of the install
    records over the other's.
  - Give it the core's own client (`gog::http()`). A client with a total request timeout
    cuts long downloads off.
  - Always stop a job by its token, never by dropping or aborting its future: file tasks
    and chunk workers are spawned on their own and would write on after the file lock is
    released.
  - A token stays cancelled: resume and retry take a new job and plan again.
  - Run jobs that write the same files (one product's depot cache, a runtime install) one
    at a time; nothing in core locks them against each other (#653). The depot rate
    limit is per download, not shared (#656).
- **Cancel leaves resumable state**, as Ctrl C does in the CLI: sidecars stay (04 §4), and
  the job shows `cancelled` with a resume action.

As built (PR F3, downloads, `core/download/`):

- **Lane.** `game.download` uses the offline installers only. Depot downloads come with the
  install flows.
- **Selection.** `selection` is optional. Without it: installers for this system
  (`gog.platform`), in the configured language, no extras and no DLC; a game with none
  for this system gets the Windows installers, with a warning.
- **Planning** reads the product (and the owned ids, for DLC) and local files. It resolves
  no link, fetches no checksum and creates nothing, so sizes are GOG's listing figures and
  file names appear when the download starts. The card shows the folder, what is missing of
  each file, what is already there, DLC left out and the free space. Too little space
  refuses the plan (class Disk); what other live downloads still need counts against it.
  A product with a queued, running or paused download is refused a second one.
- **Running.** One `AppContext`, made at the first plan, on `gog::http()`; its token
  provider takes the app's refresh lock. A job runs exactly the confirmed files; files that
  arrived since are left out and nothing is added.
- **Turns.** Two jobs download at once, first come first served, and never two of one
  product. The others show `queued`.
- **Progress** is folded from the job's events, latest value wins, and reported at most
  every 100 ms, all jobs on the same ticks. The rate is over the last 5 s, and null until
  a second has passed; there is no ETA without a rate. Set-ups, runtime installs, updates,
  DLC changes and moves fold their byte counts the same way (`core/meter.rs`), and a job
  or step that counts no bytes reports null figures, not zeros (design 26 §3.4).
- **Cancel and pause** only cancel the job's token and show the state at once. Core has no
  true pause: both keep the `.part` and sidecars, and a resume fetches the checksum again
  and loses the chunks that were in flight.
- **Resume and retry** take a new scope and plan again. The same files or fewer run
  without a card; anything added or changed is shown on the job's plan card (§4), and
  saying no puts the job back to paused or cancelled.
- **Rate limit.** `queue.set_rate_limit` changes the one limiter every download shares and
  saves it as `download.limit`, exactly as `settings.set download.limit` does (below): the
  queue, the status area and Settings show one value, and it is kept across runs. While
  `GOGO_LIMIT` is set it is refused with the same error; `rate: null` is 0, unlimited.
- **When a download, a repair or a check ends**, `game.files`, `library`, `library.stats`
  and the game's `game` are read again from this machine's download records. The library
  is not fetched from GOG again.
- **Errors** are a fixed phrase per exit class and the file's name. A file held by another
  gogo fails the job.
- **Closing the app** cancels every job's token and waits up to 5 s for the files to be
  closed.
- **Not done:** a "downloads are running"
  question on close, stopping cleanly on a signal, game status badges while downloading,
  and keeping the queue across restarts (the sidecars stay, so a new download resumes).

As built (PR F4, install flows, `core/install/`):

- **Platform.** Linux only. macOS build and set-up from the GUI are issue #676; there the
  actions answer "not available".
- **Questions.** `game.setup` plans through `linuxapp::preview`, which asks the questions
  the pipeline would ask (umu, where GE-Proton goes, Galaxy, installing Comet) and writes
  nothing. The run stores the answers, then calls `linuxapp::setup::setup`; the only
  question still open there is Galaxy's, answered from memory. A running job never asks.
- **Card.** Verb "Run setup", tier confirm: the downloads and where they go, the runtime
  and umu, the prefix (created or kept), the snapshot before a runtime change, the
  choices that will be saved, and the free space. Downloads larger than the free space
  are refused.
- **Jobs.** Kind `setup`. One install at a time, and never beside a download of the same
  game; an install takes no download slot. Once the pipeline runs the job is not
  stoppable (#652), so closing the window is refused. A waiting job can be cancelled or
  paused; resume and retry preview again, ask on the plan card if the run would do more,
  and fail if it would need a new answer.
- **Steps.** The phases the plan expects are listed up front and moved by the pipeline's
  events, under the app's own names: event texts can hold paths. Silent phases show no
  fraction.
- **Errors.** Fixed phrases per class. The core's text goes to the log only.
- **Build: source.** `game.build` takes `linux-app`'s source order (`gog::lane`): the depot
  cache, a repair of it, a depot download, else a downloaded offline installer.
  `linuxapp::source` resolves it and writes nothing.
- **Build: DLC and defaults.** An omitted `dlc` takes every owned DLC of the build; a
  rebuild keeps the recorded set, and refuses a build that lacks one. An omitted runtime,
  renderer, language or build id takes the CLI's default. There is no picker. A given
  `runtime` must be a catalog id: `path:` is refused. From an
  offline installer no DLC installers are run, and the card says which are left out.
- **Build: the launcher's `gogo`.** The `gogo` beside the app, else the first on `PATH`,
  else the plan is refused. The card shows the path: the game's launcher calls it.
- **Build: job.** The game files download first, in a cancellable step; a cancel leaves
  the resumable cache. That download takes none of the two download slots, so it can be a
  third download running, and it has a rate limiter of its own at the queue's limit
  (#656). From there the job is not stoppable. Answers are stored after the
  download, just before the pipeline runs.
- **Not done.** Setup's warnings and notes have nowhere to show, and there is no skin
  button for a rebuild.

## 6. Errors

- Every failure reaches the model as an `ErrorView {class, title, message, hint, exit_class}`.
  It is built from the core's thiserror enums, which are already redacted at construction
  (07 §4).
- The class word (Network, Disk, Auth, …) is the same one the CLI uses for its exit
  classes (07 §2).
- Skins may draw their own error states from an action's `last_error`, but the app's
  `error` widget is always shown as well (S9).

## 7. Images

- Cover art is fetched by `CoreBackend` and decoded off the main thread with `image`
  (`jpeg` and `webp` only), with dimension and byte limits. Decoding runs inside
  `catch_unwind`, since decoders can panic on hostile input.
- The decoded image reaches the scene as an `ImageId`, and skins never see a URL (S3).
- The GPU renderer uploads it into a texture cache with a byte budget (design 28 §4).

As built (PR F1, `CoreBackend`, read-only):

- **Sources read:** `account`, `app`, `library` (its filter and sort arguments are not
  applied yet), `library.stats`, `game`, `game.builds`, `game.dlc`, `game.files`, and
  the lists below (#630). Every other source gets a well-shaped empty value, so no screen
  waits for ever.
- **`apps` and `updates`** are the installed games as `apps list` reads them, with no
  sign-in and no network. They are read again after `library.refresh`, a sign-in, a
  finished install, and when the `apps`, `saves` or `updates` route is opened, since
  nothing reports what the CLI changed. A read that fails is not kept, and is said
  wherever the installed games are used (the library and its stats, a game, also one the
  library doesn't hold, the lists, the shelves' `used_by`, and the builds and DLC tabs of a
  game, which are empty then, as `this_machine` and `installed` would say "no" without
  knowing; the files tab reads only the download records): an error "The installed games could not be read" with Try
  again (`library.refresh`), never an empty list taken as nothing installed.
  The download records are read the same way: when they can't be, the files tab, the apps
  and updates lists, opening a game's downloads folder and planning a build, say "The download records could not be read" with Try
  again (`library.refresh`) instead of "nothing downloaded"; the library and a game's
  page still list the games, without their downloaded sizes, and say it once. A
  re-read after a download that can't read them leaves the library as it was.
  `updates` is the games whose cached builds list has a newer build, then those with no
  cached list, with `state` `not_checked`: reading it asks GOG nothing,
  and an empty list means every game was checked. `size` is null and `removes_dlc` false
  until `updates.check` of this session has read them.
- **`runtimes` and `renderers`** are the catalog entries of this system, without the
  helper tools, with the versions in the store and the games that name them. Nothing
  asks a publisher for the newest release: `latest` says "not checked". Unmanaged Proton
  builds, named by their folders, are left out. When the installed games can't be read,
  the shelves still show, without `used_by`, and the failure is said.
- **`settings`** is an allow-list of configuration keys, written row by row, with the
  values the app loaded at start and whether each comes from the file, the environment or
  the default. `auth.*`, `mac_app.*` and anything not listed are absent. A folder under
  the home folder is shown from `~`; any other folder, and a runtime or tool named by a
  path, says "custom path". The window adds its `gui.*` rows.
- **`doctor.all`** runs nothing when read, since the shell reads it: it holds what
  `doctor.run` found. `doctor.run` checks the built games (or one) one at a time,
  keeps the counts in memory until the app closes, and drops a game's when it is set up
  again. Notes are not counted. The keyring is not asked again for the Galaxy check, and
  not at all when only Mac apps are checked.
  A Mac app is checked on a Mac only, as `mac-app doctor` does, with limits (#797): it
  never stops a leftover process, `codesign` and `wine --version` are stopped after 120
  and 30 seconds, and a check stopped so is a warning that says "not finished". The app's
  config, `state.toml`, `launch.conf` and the run log are read with a size limit and not
  through links. The search for the game's renderer reads its `.info`, EXE, DLL and JAR
  files, which may be links to files elsewhere: only regular files, up to a size limit.
  An app Play would refuse, or one found in both Applications folders, is one failed
  check.
  `game.doctor` is what that run found about the game (#625): each check with its
  message and hint, scrubbed like other text, and when it ran. Reading it runs nothing;
  `fix` is always null (#798). A game no longer built has none. The built-in skins say "not checked yet" before a run.
- **`game.runner`** (#622) is the built Linux game as `linux-app compat`, `galaxy`,
  `display`, `wrapper` and `args` read it, from local files only. `renderer` and
  `runtime.id` drop their version, and the current value is always among the options.
  `galaxy.setting` is the game's own, `galaxy.on` whether the next launch runs Comet
  (never without one installed). `wrapper`
  and `args` (the extra args only) hide the value of anything named like a secret, and a
  folder outside home reads "custom path". A game that isn't built gets
  the neutral value: the built-in skins hide their cards about the setup unless
  `lane` is `linux_app` or `mac_app`, and "Runs with" while `renderer` is empty. Off Linux
  and for a Mac build (#797) they show "Runs with" as text (renderer, runtime, arguments)
  and leave out what the app refuses there: snapshots, setup, the cloud-save actions and,
  on the game page, Update. The Library, Updates and Installed apps pages leave out Update,
  Update all, Move and Remove the same way (#1210), and off Linux also Check for updates
  and Remove orphaned; `apps` says how each game was built. A Mac build has its `renderer`, `runtime` and `args` alone,
  each the only option, from the `launch.conf` that setup applied last: its launcher keeps
  to that until another setup succeeds, whatever the override file asks for since. A
  portable app has those it was built with. It is
  read again, with `game`, when the game page is opened. A word of `wrapper` or `args`
  with a space in it is hidden whole. A game that can't be read raises one error screen,
  not one for each source or each visit.
- **`game.env` and `game.compat`** (#626, #628) are `linux-app env list` and `compat`,
  for built games and others, on Linux. `env` has one row per name, with the sources it
  beats; a name that is secret by `is_secret` has no value at all (the app never reads
  it). Display switches count as `override`, `gogo-launch.toml`'s as `compat`.
  `compat.items` are the effective values with their layers; secrets are hidden,
  addresses and folders outside home are not shown. On a Mac, `env` is of a built game
  only, and is what its launcher exports: the environment `mac-app setup` applied last, or
  the one built into a portable app, not what an edit since then asks for. There the
  game's own variables win over the launcher's `WINEPREFIX`, `WINEDLLOVERRIDES`,
  `DYLD_FALLBACK_LIBRARY_PATH` and Vulkan driver, the reverse of Linux. A name or value
  with a line break makes the source unreadable. An applied value counts as `override` when the
  override file has the same one, else as `compat` when the app was built with it, else as
  `launcher`. Every row is `locked`. On a Mac, `compat` too is of a built game
  only, with the layers of `mac-app compat`; a portable app's values are those it was built
  with, and their source says "built into the app". So does the
  renderer an app was built with, unless the override file or the compat entry names it:
  nothing records whether gogo or a build flag picked it. What a Mac game or its app can
  write is read with a size limit and never through a link. A file with a value over 4 KiB,
  or with names and values that together are over 64 KiB or more than 500, counts as
  unreadable, and one that can't be parsed is not quoted. `env-table` draws the rows
  (#745, "As built: the env table").
- **`game.snapshots` and `game.exes`** (#624, #627) are of built Linux games. Snapshots
  come from the store's own listing, never `linuxapp::snapshots::list`, which settles a
  pending rollback first: only finished snapshots that exist (or whose drive is away),
  with the space as last measured. `exes` are the play tasks of `linux-app exes`, with a
  file name where a task has no name.
- **`game.saves`** (#623) reads this machine alone: the sync record's `last_sync`, and
  `disabled` when the cached cloud configuration says so, for a Mac build too, whose files
  are read with a size limit and never through a link. Anything else is `unchecked`,
  with no counts, files or check time, until `saves.check` has compared the game with the
  cloud. A game with no cloud saves reads `unchecked` until then, as a 404 is not cached.
- **`saves.check`** (#800) is `saves status` in the background: the remote config, the
  build-file list where a location needs it, a token and one listing. It reads only: no
  lock, no sync record, nothing written to the cloud or the game (the configuration cache
  and a refreshed sign-in are kept, as the CLI does). One check per game at a time, refused
  while a job holds the game or it is starting. A game with cloud saves off is told so
  without a sign-in. The token is refreshed one at a time with everything else that uses
  the session.
  - **What it keeps**, in memory for the session: the state, counts, files, quota, notes,
    skipped locations and the check time. `state` is one word: `conflicts` first, else
    `to_pull` (downloads or local deletions), else `to_push` (or a push left pending),
    else `in_sync`; `unchecked` when the only differences are files that couldn't be read
    or a damaged cloud object, or when locations or cloud files were left out and nothing
    was compared.
  - **Notes** are what `saves status` says beside its table: an old copy of the locations,
    a record for another client (which is then no record, in this source's `last_sync`
    too), a pending rollback or push, and cloud files with no place on this computer.
  - **Skipped locations** (#1040) are each a location's name and why it can't be synced,
    in the app's words, with no path: a path gogo can't use (also an unknown variable or
    an unusable name), a location for the macOS version only, another location of the same
    name, two folders that differ only in case, one outside the game and its Wine prefix,
    and one in the game's folder whose list of the game's own files gogo couldn't get.
    Core's own message names variables and the prefix, so it only goes to the log (debug).
    They replace the note that counted them, so a skin shows them or says nothing about
    them.
  - **A location's name** is GOG's, so it is made plain before a skin sees it:
    one line without direction embeddings, overrides, isolates or marks and without
    zero-width characters (any of which could turn the app's sentence around it), cut at
    60 characters, an address hidden, and "a save location" when nothing is left.
  - **It is dropped** when a job on the game ends (not when it starts), when the game's
    settings change, when the app starts the game, when its launcher registers and when it
    exits, at a sign-in, and when the sync record's `last_sync` is no longer the one it was
    made against (a sync from the CLI). A game started outside the app, or another
    machine's upload, isn't seen: `checked_at` says how old the answer is.
  - **The sign-in** is kept after every refresh made through the app's session, and again
    when the check ends, however it ends. The content system's calls (the build-file list,
    a build manifest) refresh an expired token by themselves, outside the app's lock; the
    app refreshes through the lock just before, so this needs a token that expires in
    between.
  - **Errors** are in the app's words; the core's name commands and folders, so they only
    go to the log.
- **`saves.pull`** (#805) is planned as a dry run of `gogo saves pull` and run by core's
  own runner, so the order, the locks, the `cloud-pull` snapshot and the backups are the
  CLI's (design 22 §12e).
  - **Refusals before anything:** the common busy check, a game that isn't built, one
    with cloud saves off, and a running game.
  - **Conflicts** are asked during planning, on the app's conflicts dialog: each file
    takes keep this computer's, keep the cloud's, keep both or skip, as far as the run
    offers them, with one control for all. Nothing is chosen in advance. `prefer` settles
    what it can without asking, as the CLI's `--prefer` does, and a side the action can't
    take is refused. The card still lists every file.
  - **The card** has a line for every save that is overwritten, deleted or kept aside,
    with the size and time of both sides; the files added are counted. It names the backup
    folder (home as `~`) and the snapshot, and warns of what is left alone. The save
    locations that can't be synced are one warning, how many and that the Cloud saves tab
    says why: named with their reasons, they would not fit the smallest window. A conflict
    says who settled it: the user, or the skin's `prefer`. Anything overwritten or deleted
    on this computer makes it destructive (a 1 s hold). A `both` loses nothing, a copy
    being kept under another name, and core takes no snapshot for it: it keeps the plain
    card. `cloud_saves.keep_backups` is what planning read.
  - **Drift.** The check after the confirm plans again, and any other result is a new
    card. The job then holds the run to the card: `Decide::review` compares every file's
    operation, answer and both sides under core's locks, and refuses with nothing changed.
  - **The job** (`saves`) takes the game's lease like the other jobs on a game and is
    never paused, retried or resumed. It can be cancelled while it waits, not once it
    runs (#652). It fails when a file ends otherwise than the card said: what the card
    already listed as left alone (a skip, a damaged or unreadable file) doesn't. The
    sign-in is kept when planning or the run ends, however it ends.
- **`saves.push` and `saves.sync`** are the same flow over core's push and sync (design
  22 §12f).
  - **The gate** is `GOGO_CLOUD_WRITES=1` in the app's environment, as for the CLI,
    until the live write test has run (design 22 D2). Nothing in the app or a skin changes
    it. Off, both actions are refused before anything is read, a sync that would only
    download included (use pull); core refuses a write again at run time.
  - **The card** also names every cloud save that is overwritten or deleted. That makes
    the run destructive with the game's title typed (design 26 §4.8), and the card says it
    can't be undone, though copies are kept on this computer. A sync that only overwrites
    files here asks for the hold.
  - `no_delete` is the CLI's `--no-delete`.
- **`saves.backup`** (#854) is core's full backup (design 22 §7.5, §12h): a dry run for
  the card, the run as a `saves` job on the game's lease.
  - **Refusals:** not set up on this machine, a set-up of the game or another job on it,
    no cloud saves, and nothing in the cloud (said as an error, since the app draws no
    "nothing to do"). A running game doesn't refuse it, and the cloud-writes gate is not
    asked.
  - **The card** is the plain one: the file count, the download size and the folder (home
    as `~`, outside it "custom path"), and that nothing of the game or in the cloud
    changes. A cloud with only deletion markers says they will be noted.
  - **The job** is held to the card: it downloads nothing when the cloud then holds more
    than the card's size plus the larger of 5% and 1 MiB, and says when the file count
    differs. It can be cancelled while it waits and while it runs (before the next batch
    of downloads; the folder stays `.partial`), so closing the app doesn't wait for the
    whole download. It leaves the last saves check in place, and fails when any file
    couldn't be saved, naming how many were and where.
- **The built-in skins** offer Check now for every game, Pull once it has been checked,
  and Push and Sync only while `game.saves(id).cloud_writes` is true (#634). The conflicts
  are decided in the app's dialog; the inline `saves-conflicts` widget is not drawn yet.
  Back up cloud saves is on the saves page too, before any check, and hidden for a game
  whose state is `disabled` or `no_remote_config`. The game page's saves tab and games
  not set up here don't offer it. The saves page's card and the game page's saves tab list
  the skipped locations under "Can't sync", one line each with the name and the reason,
  three at most, then how many more. `scripts/gui-headless.sh saves` walks a backup's card
  and a pull on fictional data.
- **Neutral values** (#648) pick the careful word (`galaxy.setting` `default`, `state`
  `not_installed`) and a null `checked_at`.
- **Loading.** While a source the route reads has no value, an app-owned "Loading" layer
  is over the last screen; only Esc acts. A read that fails still writes an empty value.
- **Failures** that no call waits for go through `Failures`, which the model hands the
  backend in `Backend::attach` and turns into error screens.
- **Covers** are asked for by the renderers (a handle `art:<id>:cover` or
  `:background`), so only drawn ones are fetched: the address comes from the product's
  public page (`GET /v2/games/{id}`, no credential), https and GOG's image hosts only,
  redirects included; body at most 8 MiB, at most 4096 px a side and 16 MP checked
  before decoding, an allocation limit, `catch_unwind`; shrunk to about twice the drawn
  size, 128 MiB in memory (least recently asked for goes first), and kept as JPEG under
  the cover cache (§9), named by a hash of its address, so a changed picture is fetched
  again; offline, whatever is kept is shown. The logo is a PNG, so it has no picture.
- **Description** HTML becomes plain text without addresses.
- F1 read only. Besides `library.refresh`, `account.sign_in`, `game.download` and
  `queue.set_rate_limit`, plans and runs are refused.

As built: GOG's playtime (#964, `core/playtime.rs`):

- A game's `playtime` is GOG's figure for the account (`gameplay.gog.com`, `time_sum` in
  minutes, `docs/24-gog-playtime.md` §2), as seconds. GOG's 0 (never played) and a figure
  not read yet are null, so nothing shows. It is filled on the `game` source only: the
  library and the lists leave it null, as no skin shows it there.
- **When GOG is asked.** When a game's page opens (its `game` source is fed, or the `game`
  route is opened again), if the figure kept is older than an hour. Never for the whole
  library, never at start, and never while the page waits: the page reads what is kept,
  and is read again once GOG answered with a different figure. One ask per game at a time;
  after a failure the game is not asked again for five minutes.
- **What is kept.** Core's `playtime.json` in the state dir (06 §1), with the account's
  user id and each figure's read time. It is read once per sign-in, so a figure from an
  earlier run shows at once. Another account's figures are never shown. A sign-out and a
  sign-in both delete the file and what the engine holds, and a fetch that began before
  either keeps nothing of what it read (the file's writes and its deletion take turns).
  So the file only ever holds the signed-in account's figures, and no file means no one
  is signed in: the CLI's `apps --json` reads it as it is, without the token store.
- A failure keeps what was there and is logged, redacted (07 §4); no error shows.
- `gameplay.read_playtime = false` (05 §3): GOG is not asked and nothing shows.
- **Played** is GOG's figure plus the local play GOG doesn't hold yet (docs/24 §8.2),
  read from `sessions.json` after each read or send pass: sessions not sent (waiting,
  sending, or never to be sent but played: reporting off, no account, the suspend clock,
  too late, rejected) by their seconds, and sends GOG hasn't confirmed by their minutes.
  Sessions the checks don't trust and other accounts' never count. This holds with
  reporting off too. Nothing shows while GOG's figure is unknown.
- **Confirming a send.** A send keeps when it was claimed and when its report ended
  (taken once GOG's answer was in), and a figure when it was asked for (taken just before
  the request goes, the token got), all in milliseconds by the wall clock. A figure asked
  for from a send's end on holds it; one asked for between its claim and its end is no
  proof of it, whenever it came back, and is never a base. An ask answered after a later
  one doesn't replace its figure. The engine keeps a per-game base in `sessions.json`:
  the figure asked for last before the first send not yet confirmed (written when a newer figure replaces it,
  dropped once no send after it is left; kept in memory over a read of the store until
  the store has it). Send k counts until a figure asked for after it reaches the base plus
  the minutes of the sends claimed after the base up to k, or 24 h after it. A send with no base
  (made before any figure was read) counts until a figure is asked for after it.
  `local_play` is a pure function of the sessions, the base, the figure and the time.
- **Sending** (reporting on): at backend start, after a game exits, and after the toggle
  turns reporting on. A pass reads the sessions, sends what waits (core's `send_pending`,
  each report with its own 20 s), then asks GOG again for the figure of each game sent,
  however fresh the kept one, and reads those pages again. One pass at a time: a pass
  asked for while one runs runs once more after it. A pass is spawned, never awaited by a
  page, and cut off after 2 minutes; this process's claim cut off there is settled
  `maybe_sent` at once (D5), tried again while the store is busy, and the games it sent
  before the cut-off still get their figure asked for again. A sign-out or sign-in
  meanwhile (the account epoch), or reporting turned off, starts no further report: the
  pass's token is refused, asked again just before each report, and the pass ends before
  the fetch. A failure is logged, never shown.

As built (PR F2, sign-in):

- **Flow.** `prompt_for(account.sign_in)` opens GOG's page (`xdg-open` / `open`; the
  address is shown only if that fails) and asks for a secret. A token store that could
  not keep the result refuses before the browser opens. The plan has nothing to show, so
  the answer runs it at once; the exchange runs on the runtime under an app-owned
  "Signing in…" layer, and a failure comes back through `Failures`. Success reads every
  source again.
- **A refreshed sign-in that can't be saved** is said once, as an error screen with Close
  (class Auth, "The sign-in could not be saved"), in the app's own words: never the
  store's message, which can name a file. The session stays signed in, and every later
  save (after each read and each job) tries again without a word. A save that works, a
  sign-out or a new sign-in lets the next failure be said again. A save that ends after
  its sign-in was signed out or replaced, or after a sign-out has started, raises no
  warning; a sign-out that starts at the same instant may still see it.
- **The dialog** is the app's own layer: Paste, Clear, Open the page again, Sign in,
  Cancel (initial focus). Open the page again puts what the open did in the dialog's
  words, as the first open does: with no browser started, the page's address to open by
  hand. Paste only (also the primary modifier and V). The clipboard is
  read only for a press made after the dialog had been up for the dwell time; the shell
  reads it and hands the app at most 4 KiB. That cap is applied after the library has
  read the whole clipboard, the libraries' own copies are not wiped, and the clipboard
  is deliberately left as it is after a paste. The press must also be a fresh one, as
  for any answer. The app keeps the parsed code, never the
  pasted text, and the screen and assistive technology are told only whether a code is
  there. Fixed colours: skin tokens are a follow-up.
- **Error screens** (S9) are drawn the same way, with Close. An `ErrorView` may carry a
  retry, an action and its arguments (`library.refresh` for a failed library read): its
  screen adds Try again, which closes it as Close does and then runs the action like a
  skin's control. The other safety screens
  came with #614 (§4).
- **Secrets in memory.** The model's `Secret` and the copies the app makes are wiped on
  drop; gogo-core and gog-warp take the code as an ordinary string.

As built: sign-out (#806, `core/sign_out.rs`):

- **Card.** It names the configured store the sign-in is removed from, and with
  `purge_state` each thing deleted (design 02 §3) with its folder: from `~`, or "custom
  path". Games, downloads, saves, prefixes and settings stay. While a game runs it warns
  that the game keeps its own Galaxy sign-in until it exits. Nothing is revoked at GOG.
- **Refused** at the plan, at the confirmation and at the run while a job is queued,
  running or paused, or is still closing its files, and while a sign-in is under way. No
  job so outlives the sign-out or writes records the purge deleted.
- **Run.** Off the UI thread, as a keychain can wait for the user; until it ends every
  other action is refused, `job.resume` and `job.retry` with it, and no job gets a
  token; a sign-in is refused too, whichever way it is asked for. One lock is held over a
  token write and over the clear with the session's reset, so a write under way can't
  bring the sign-in back; core's own writes go only to a store that still holds this
  account's tokens (02 §4).
- **After it,** what was read for the account is dropped (account, library, save checks,
  doctor checks, verify results, update-check sizes, and after a purge the record of
  downloads and the covers in memory) and every source is read again. A doctor run or
  update check under way keeps nothing more: its catalog entries are written to the
  product cache under the lock a purge holds, and only if no sign-out began since the
  check did.
- **Closing the window** waits for a sign-out under way, so a purge is not cut short. A
  store that hasn't answered the clear within 20 seconds is given up on: nothing is
  deleted yet then.
- **Covers.** A picture asked for before a purge ended is not written to the cache.
- **A failure to clear** the store is shown as an error; nothing is deleted or dropped
  and the app stays signed in. What a purge could not delete is said too, and logged.
- It is not in the command palette.

As built: a game's runner settings (#801, `core/actions/`):

- **The CLI's calls.** `runner.set_renderer` and `set_runtime` write the key into the
  game's override file, `next_renderer` is `manage::next_renderer`, `set_display` is
  `display::set_display` and `set_galaxy` is `galaxy_switch::set_galaxy`. The next
  launch applies them; unlike `--retarget`, nothing is set up at once.
- **Only what a select offers.** A renderer or a runtime must be one of the catalogue's,
  so a skin can't name a folder (S3). Picking the runtime the game already has changes
  nothing, which keeps its pinned version.
- **Downloads ask first.** A runtime that isn't here (or whose managed copy changed) and
  Comet turned on without one show a card with the download and its size. Confirming
  queues a job beside the set-ups, in their one-at-a-time lane: the runtime job writes
  the key and runs set-up, as `--retarget` does, asking set-up's questions first
  (`linuxapp::preview::setup_on`); the Comet job turns Comet on and installs it. Neither
  can be stopped once it runs. The runtime job refuses a running game, which the CLI
  does not check. When Comet's size can't be read, nothing is offered and the setting
  is written alone, as the CLI does.
- **A failed download changes no setting.** The runtime key is put back when set-up
  fails, and Comet is installed before it is turned on. The CLI leaves both written.
- **Where.** Linux, a game set up here. A Mac build is refused: core would write Linux
  keys it never reads.
- **One at a time.** The setters take no lock in core, so the app writes them from one
  queue, in the order asked, and refuses them while the game's set-up or build is in
  the job queue. A running game is no refusal: the change is for its next launch.
  Closing the app waits for what was asked. A set-up or a build waits for the writes
  asked before it, since it writes the same file.
- **The game's own setting.** `set_renderer` writes unless the override file already
  says so, whatever applies without it. `proton-default`, which the select lists only
  while nothing is set, changes nothing.
- **The log** never gets core's text about a settings file it can't read: it quotes
  the broken line.
- **After a write** the game's sources are read again and its doctor findings dropped.
- **Warnings** the setters return are only logged (#817).
- **Listed jobs.** The app lists these jobs in `queue` whatever the action's kind
  (`Jobs::add_listed`).
- **Typed values.** `runner.edit_args`, `edit_wrapper` and `env.edit` ask in the app's
  prompt. An answer that can't be saved is asked again with the reason, and no reason
  quotes what was typed. A card comes first only when there is something to warn about
  (a `gamescope` wrapper without `--`, a variable gogo sets itself); it shows no value.
  - Args and the wrapper are one line, split as a shell splits words
    (`envargs::split_words`: quotes and backslash, nothing expanded), prefilled from the
    game's own settings. A word that holds a secret (by `is_secret`, or one the
    scrubber knows) shows as `@hidden-1@` and is put back when saved; a changed
    placeholder is refused. A line too long for the field is not edited in the app. So is a
    hidden value moved away from the option that makes it secret (it would be shown
    from then on), a save after the stored line changed under the open field, and
    opening a line that already holds something like a placeholder.
  - A secret-named variable's value is pasted into the secret screen, never typed into
    a field, so the planning step may now ask for a secret. Other values start from the
    game's own setting, unless the scrubber knows something in it; an empty answer to
    an empty field keeps what is there. Without a name, the name is asked first.
- **`env.unset`** shows a card: the variable and what takes its place, no value. A row
  that isn't the user's own is refused.
- **`env.remove`** is `env.unset` for a row whose name is not a valid variable name
  (`stray`). The row's `name` is only how it is shown, spelt out as `\u{..}`, so the row also
  carries `stored`: `x` and the hex of the stored name's bytes, set only when the user's own
  layer holds it. The backend decodes it (even length, at most 256 bytes, lower-case hex, text),
  refuses a name `check_key` accepts and one the user's layer doesn't hold, and takes exactly
  that key through core's `remove_stray_env` and the same atomic save as an unset. The card
  shows the spelt-out name, never a value. The action is app-only: the loader refuses a skin
  that binds it, `Model::invoke` refuses it, and only `Model::invoke_app` takes it (for the
  env table's own Remove).
- **The environment** can be set for a game that isn't set up yet, as in the CLI; the
  runner settings need a set-up game. Core's errors and warnings about words and values
  may quote them, so the app neither shows nor logs them.
- **Snapshots.** `snapshot.create` asks for a label, then shows a card;
  `snapshot.delete` shows a card and asks for the game's title typed; `set_auto` shows a
  card to turn on and runs at once to turn off. Plans are core's `plan_create`,
  `plan_delete` and `plan_auto` and write nothing; a card says when the game's folder
  is converted to a subvolume first. A running game and core's other refusals refuse
  the plan, and core checks them again under its locks.
- **Rollback** is a plan card and then the typed title, and its job is of the kind
  `rollback`. The card is core's plan: the target, the snapshot taken first, the
  override lines that change (secrets hidden by core, for the CLI too) and the saves
  copied aside. `drop_saves` is the action's; the override is always restored (the
  CLI's `--keep-override` is not offered). The build's file list, when the depot cache
  lacks the build, is fetched as the CLI does (`rollback::fetch_build_files`); signed
  out or offline the card says it checked without one. The finished job's steps say
  where the saves went. A rollback that stopped part way is offered as its own card,
  which only finishes it.
- **Turning autosnapshot off** is a plain write on the settings queue, with no job
  and no wait for the game.
- **Snapshot jobs** are listed in `queue` with the kind `snapshot`. A job that removes
  data is cancelled by a pause and never resumed or retried: the action is asked
  again. A job's words and errors, which a skin reads, name no folder outside home: an error's
  message that would is replaced as a whole, as a doctor check's message or hint is. One holds the game's download lease and waits for
  the writes asked before it; while it is queued or running the game's settings are
  not written. It can be cancelled only while it waits: core takes no stop signal
  (#652), so a running one can't be stopped, the window refuses to close, and closing
  the app waits for it. A killed run is settled by core's journals, which every
  snapshot change settles first.

As built: play and file actions (#802):

- **Open folder** (`core/folders.rs`). The app finds the folder from what is on this
  machine and starts `xdg-open` (`open` on macOS) on it, as it does for the browser. A
  folder that isn't there is refused and none is made.
  - `game`: the built game's files, else the folder of its downloads (the base game's
    before a DLC's). On macOS only the downloads.
  - `prefix`: the game's prefix. `logs`: its launch-log folder. Linux only.
  - `saves`: the first cloud-save location that exists, by the cached cloud
    configuration. Nothing is asked of the cloud. Linux only.
- The built-in skins' game page offers the game folder, the prefix and the logs under
  "More"; the saves page offers the save folder.
- **Play and other programs** (`core/play.rs`; on macOS `game.play` without an `exe` only). The app starts the game's
  `launch.sh` as the menu entry does: no pipes, a process group of its own, so closing
  the app leaves the game running. `exe.run` adds the arguments of `linux-app run`.
  - Refused: not set up; a set-up, build or snapshot job of the game in the queue; a
    DLC change or rollback that stopped part way; anything of the game running.
  - From the press until the launcher has registered (it may set up first) the game is
    *starting*: a second press is refused, and so is whatever would change the game (a
    set-up or build, a snapshot action, a runner or environment setting, and a job of
    these taken up again). Registered means the launcher's own record, with its start
    time. The game's sources are read again then and when it ends; nothing else
    watches it.
  - The launcher inherits the app's environment, the user's session, except
    `LD_LIBRARY_PATH` and the app's own `GOGO_GUI_*` variables.
  - A game that ends early is the launcher's dialog to tell. A launcher that exits with
    an error code before the game ran gets the app's error screen too ("The game did not
    start", logged with the game's id only): it may have no dialog tool, or die before it
    shows one, so after its own dialog the user may see a second one. For a launcher of
    version 19 or later (`launch.sh` says which) the app names a file in
    `$XDG_RUNTIME_DIR/gogo-gui/` (a private dir of the user's, else none is asked for) in
    `GOGO_LAUNCHER_STARTED`; the launcher creates it once
    the game ran (design 18 §7.4), so the answer is there when the launcher has ended,
    whatever the timing of the app's polls. Its refusals after registering (a move in
    progress, the game's folder moved away, a wrapper that never ran the game) leave no
    file and are said. An error exit after the file is there is not said: many games
    exit with one on a normal quit, and a runner that fails after the game step started
    counts as ran. With an older launcher, or no private `XDG_RUNTIME_DIR`, the app goes by
    registration: an error exit before the launcher registered is said, one after it is
    not. A one-off has no dialog, so the app raises an error screen when one exits with
    an error code, before or after registering, and asks for no file; `game.play` with an
    `exe` is a one-off and is said the same way. One that a signal ended (someone closed
    it) is never said. When how a launcher ended can't be read, that is logged and not
    said.
  - On macOS (#986) the app runs the launcher inside the game's `.app` directly, not
    through `open`, so that it is the launcher's parent and learns how it ended. The
    bundle is the one `state.toml` records or, when that is gone, the one of the same
    name in `/Applications` or `~/Applications` (#1183), which Play then records under the
    game's lock (when the lock is busy it starts the game and records next time). With one
    in both, Play names the two and starts neither. Its config must name this game, and
    `CFBundleExecutable` must be a plain file name in `Contents/MacOS`. The bundle, its
    folders, the launcher and its config must be real files and folders of this user or
    root (as an app installed with an administrator's password may be) that
    not everyone can write, as another user may have put a bundle where the game's used
    to be. One that a group can write is accepted: builds before #1183 made it under
    umask 002.
    Refused: no `state.toml` (a portable bundle has none), the bundle gone, or anything of the game
    running. The file for "the game ran" is in `gogo-gui/` in the user's temp dir, by its
    real path and with the same checks.
  - On macOS a failure is said once: by the launcher's own alert, or else by the app.
    The launcher makes `<file>.told` when its alert was shown (design 16 §8). A bundle
    whose launcher has no version, or no private temp dir: the app goes by registration,
    and takes the user as told when this launcher logged an alert in `launch.log`, which
    says that it came to the alert, not that it was displayed.
  - A game whose launcher is registered has the status `running` on both systems, as of
    the last read of the sources; nothing polls for it.
  - The built-in skins list the programs beside the primary one on the game page's Setup
    tab, one Run button each.
- **Verify and repair** (`core/download/verify.rs`, both platforms). The logic moved
  from the CLI into `gogo::engine::verify`, so both check and repair the same way.
  - `game.verify` is a `verify` job over the recorded downloads of the game. It holds the
    game against downloads, hashes with no network while the checksums are cached (a
    missing one is fetched only when signed in, else the file is listed as not checked)
    and can be cancelled between two reads; resume and retry start over. A damaged file
    ends it `failed`, class CORRUPT. A file that is gone is listed as not checked, not
    as damaged, and the records are read when the job gets its turn.
  - What it found is kept in memory: it fills `game.files.verified` and is what
    `game.verify_fix` fetches. A download of the game, and so a repair, drops it, and
    so does any change of a checked file's size or modification time.
  - `game.verify_fix` is a download job with its own card. It downloads each damaged
    file whole, whatever is on disk. A resume plans those it has not downloaded since
    the check. Refused while the game is starting.
- **Remove and prune** (`core/actions/remove.rs`, Linux only). `apps::remove` of
  gogo-core, as `apps remove` and `apps prune --orphaned`.
  - The card lists what goes of each game and what stays; a running game, or one the
    app is working on or starting, is refused (a prune leaves it out and says so).
  - Each game is a job of kind `remove`: listed, unstoppable once it runs, never
    resumed or retried. An interrupted move is finished first by the run, never by the
    plan. A game that is no longer as the card showed it (its folder, size, snapshots,
    saves set aside, whether it can be reached or is a link, or, in a prune, whether its
    menu entry is still gone) is left alone, at the run as at the confirmations.
  - A title with nothing in it is asked as `game <id>`, so it is still typed.
  - Lines a job shows, which a skin reads, name no folder outside home.
  - Saves set aside by rollbacks are always kept, and the card says where (#834).
- **Move** (`core/actions/relocate.rs`, Linux only). `linuxapp::relocate` of gogo-core,
  as `linux-app move`; `--adopt` stays with the CLI.
  - `chosen` asks `PromptSpec::Folder`. The app opens the desktop's folder chooser for
    it (the XDG FileChooser portal) and answers with the pick through
    `Model::folder_chosen`, which no skin can call and which only leads to the plan
    card (S5); closing the chooser cancels. The same screen has a field to type the
    path into, for a desktop with no chooser. The folder is a game library: the game
    goes to `<folder>/<gogid>`, and core's library rules apply.
  - Across filesystems the plan is destructive. The card's yes covers exactly the
    snapshots it listed, the place the game is in and the way it goes: the run refuses
    one that has come to differ, and a move agreed as a rename never becomes a copy
    (`MoveOptions::no_copy`).
  - The chooser is given up after ten minutes, and the field stays.
  - A `move` job with progress for copying and comparing. A cancel while it runs is
    only asked: the job shows `cancelled` if core stopped, `done` if the data was
    already in place. It is never resumed or retried.
  - The built-in skins' installed apps page offers "Move…" and "Move to default folder".

As built: updates (#803, #782):

- **Planning** (`core/actions/update.rs`, Linux only). The network half of
  `linux-app update`'s plan moved to `gogo::linuxapp::update_fetch`, so the app and the
  CLI pick the target and refuse the same way. It needs a sign-in, reads GOG on every
  plan and again on every confirm, and writes nothing in the game.
  - Only a depot-lane game built for Linux here is updated. A game from the offline
    installer is refused with the way out: download, then set up again. Core's other
    refusals are said by kind in the app's words.
  - The card is a promise: with "a snapshot is taken first" the run changes nothing if
    none can be taken, and without it none is taken. An update that would do nothing
    says "Already up to date".
  - Also refused: running, starting, a job of the game, a half-laid change, a rollback
    that stopped.
  - The card: the versions, whether it continues a stopped download, the snapshot (or a
    warning that there is none, so no undo), the download as an upper bound, the files
    and DLC that go, the DLC that stay. A downgrade or a removed DLC makes it
    destructive: the title is typed.
- **The `update` job.** One update runs at a time; it holds the game against downloads
  and takes a download slot. It can be cancelled while it waits and while it downloads,
  not once files are laid, and the window follows the same rule. It is never paused,
  resumed or retried: pressing Update again shows a new card, which continues a stopped
  download. Core checks that the game is still as planned.
- **Finish and undo** (`game.update_finish`, `game.update_undo`). For a lay that
  stopped: `update_state` (on every `GameSummary`, so the library and the Updates page
  see it) says `half_laid`, and the built-in skins' game page offers both; their cards
  and rows say "Finish update" and open that page. Unlike core's automatic recovery, the
  way is the user's: `update::settle_half_laid` refuses to finish when the files it
  needs are gone, to undo once the new build is recorded, and either way when the
  stopped update is no longer as the card showed it. Both are unstoppable `update` jobs.
  A DLC change that stopped is not theirs: `dlc.finish` and `dlc.abandon` settle it.
  Finishing a lay that takes DLC out asks for the title. `download_stopped` offers
  "Continue update" on the game page, the library card and the Updates row, which is
  `game.update`; it isn't said once the cached builds list no longer has the build it
  was getting.
- **The check** (`core/update_check.rs`, `updates.check`). Only the "Check for updates"
  button starts it. For each Linux game set up here it refreshes the builds list in
  core's cache (an offline-installer game: its catalog entry) and, for a newer depot
  build, reads its manifest for the download's upper bound and whether an installed DLC
  goes. Those two are kept in memory for the session and match only the same installed
  and newest build, by their ids. For a game whose update stopped while downloading, the
  row and the check are about the build it was getting, which Update continues. One check runs at a time; games it couldn't check are counted in one
  error. A row with `state` `not_checked` has no Update button, and "Update all" shows
  only when an update is known.
- **Update all** (`updates.apply_all`). Without `ids`: the Linux games known to have a
  newer build. Each is planned in turn as `game.update` plans it, and one card holds
  them all, each under its title, with the downloads summed. A game that can't be
  updated is listed with the reason and left out; if none can, an error says why. A
  removed DLC or a downgrade in any makes the batch destructive: a hold, as there is no
  one title to type. Confirming plans every game again. Each gets its own `update` job.
- `GameSummary.update` is set for a game whose cached builds list has a newer build.
- The built-in skins' Builds tab offers "Switch" on the other builds of an installed
  game (`game.update(id, build)`).

As built: DLC actions (#806, `core/actions/dlc.rs`, Linux only):

- **Core** is `gogo::linuxapp::dlc_change` (design 19 §8.1), behind the pipelines. Every
  line and refusal is the app's own; core's text goes to the log only.
- **Planning** needs a sign-in only where it reads GOG: an add, a depot-lane removal,
  and finishing a stopped depot download or offline-installer add. None for a removal
  on the offline-installer lane or finishing one, for finishing a lay or dropping a
  leftover record, or for `dlc.abandon`. It writes nothing and runs again at the
  confirmation. An offline-installer game with no recorded language is
  asked for it before the card. Nothing to add or remove is said.
- **Refused** at the card, the confirmation and the job's start: while the game runs or
  starts, after a rollback that stopped, and while a set-up or any other job of these
  actions for the game is queued or running. A plain download of the game is waited
  for, as a removal waits. A job that finds the game's build, version, language or
  folder, its installed DLC or the stopped change other than the card saw them does
  nothing, and core checks the first four again under the game's lock (design 19
  §8.1).
- **Cards** use the plan's own figures. An add: download and disk sizes, the snapshot (or
  that there is none), GOG's install scripts, whether the DLC stays in the download
  cache; on the offline-installer lane that Proton or umu is downloaded first and that an
  installer can't be stopped midway. A removal: what is deleted, put back and
  downloaded, and that saves made with the DLC may not load. An abandon: what is
  discarded; on the offline-installer lane that written files stay, the game may be half
  installed, and a snapshot can undo that.
- **Jobs** are `dlc_add` and `dlc_remove`, `dlc.abandon` among them (it may delete
  gigabytes), so nothing else changes the game, sign-out is refused and closing waits
  while they are queued or running. One that downloads takes a download slot; one that
  may provision a runtime shares the runtime store. The download limit applies. None is
  resumed or retried, and a pause cancels: the action is asked again, with a new card.
- **Stopping.** A job can be cancelled while it waits or downloads, not once files are
  being changed. On the offline-installer lane it stays stoppable while another
  installer or uninstaller is still to start: a cancel then takes effect after the one
  running, the job ends `cancelled`, and the stopped change stays for `dlc.finish` or
  `dlc.abandon`. Closing the window follows the same rule.
- **A stopped change** shows as `game(id).dlc_state` and `dlc_abandonable`, read where
  its record is (a download into the depot cache walks the cache), and again after
  every DLC job, however it ended, and when the game's page is opened; `game.dlc(id)`,
  whose installed flags go with them, is read again at the same times. Only the flags
  come from this machine each time: what GOG lists and who owns it is kept from the
  first read until a refresh, sign-in or sign-out, so opening the page asks GOG
  nothing, and a refresh that fails keeps the rows, which then count as not read: the
  next time the page is opened GOG is asked again. `dlc.finish` of
  a removal asks for the title; `dlc.abandon` asks for a hold.
- **The built-in skins' DLC tab** has, on Linux and for a built game (`lane`
  `linux_app`, which an offline-installer game reports too): "Add" on an owned DLC that
  isn't installed and is in the build, "Remove" on an installed one, and "Add all…"
  while one can be added. While a change is stopped they say so and offer "Finish", and
  "Abandon" while `dlc_abandonable`, in place of those. The overview's "Add…" shows
  under the same conditions as "Add all…". `scripts/gui-headless.sh account` walks the
  account menu's sign-out card and a DLC card on fictional data.

As built, the machine and settings actions (#804):

- **`settings.set`.** The window keeps `gui.*`; the only other skin-settable key is
  `download.limit`. The value is read as `GOGO_LIMIT` is (bytes per second, units
  allowed, 0 unlimited, at least 32 KiB/s otherwise) and written as an integer into the
  settings file: comments kept, a symlink followed, the file synced and then replaced in
  one step, and nothing written if the result would not load or the file holds that
  rate already. The app's writes of the file, this one and the answers a set-up or
  install stores, take turns. The queue takes the new rate at once and `settings` shows
  it. `queue.set_rate_limit` goes the same way. While `GOGO_LIMIT` is set the change is
  refused. The error says what is wrong in fixed words, never the file's text.
- **`settings.open_file`.** Opens the settings file (`GOGO_CONFIG`, else the platform's)
  with `xdg-open`, or the text editor (`open -t`) on macOS. A missing file is first
  made, holding one comment.
- **The settings file is read again** when it changes and on `library.refresh`.
  - Its folder is watched, as for skins: 100 ms of quiet, 1 s at most. Only the file
    counts, and an editor's rename over it is a change.
  - A folder missing at start-up is not watched; the watch starts once
    `settings.open_file` makes it, or at the next `library.refresh`. A refresh also
    starts the watch again, as removing the folder and making it again ends a watch
    unseen. There is one watch at a time.
  - When the watch sees a change, a missing or empty file is not read: an editor can
    leave it so for a moment while it saves. The rows and the rate stay as they were.
    `library.refresh` takes the file as it is, so a file emptied or removed to go
    back to the defaults applies there.
  - Reading, applying and the app's own writes of the file take turns, so an older
    read is never applied after a newer write.
  - What applies at once: the `settings` source, and `download.limit`, which the queue
    takes as `settings.set` gives it (`GOGO_LIMIT` still wins). The `linux.*` keys are
    read from the file whenever core needs them, so they apply at their next use.
  - What waits for a restart: everything else the engine was made with (the download,
    network, library, snapshot, save-backup, GOG and catalog keys, and the token
    store). Their rows say `restart: true` while the file's value differs from the one
    in use (a folder by its path, though two folders outside home both show as
    `custom path`); the built-in skins show "after restart".
  - Nothing safety-related moves: the skin-settable keys (S21) are the model's list,
    and the cloud-writes gate is `GOGO_CLOUD_WRITES`, never the file. A file that no
    longer loads leaves the rows and the rate as they were, with a warning in the log.
- **`app.open_url`.** The app makes every address: `login` is the sign-in page, `docs` the
  project's README, `support` its issues page, and `store_page` the game's page in the GOG
  store, `https://www.gog.com/en/game/<slug>`, from the slug the account or the catalogue
  gave, and only if it is a plain word. Without a game or a slug, an error. The built-in
  skins offer "Store page" in the game page's More menu.
- **`runtimes.install`, `renderers.install`.** Linux. Only what the matching list shows,
  as `gogo runtimes install` and `gogo renderers install` would. Planning reads the
  release from GitHub and writes nothing; the first GE-Proton beside a Steam, with
  `linux.proton_dir` unset, asks the same question set-up asks. A version already cached
  is a plan with nothing to do. Confirming plans again, and the job installs the agreed
  version. The `runtime_install` job has no game; its steps are Download and Unpack. It
  can be stopped while it looks up and downloads, which removes the partial file, and not
  once it unpacks. It is never resumed or retried. A stop and the
  start of unpacking take turns, so a stop is either honoured or no longer offered. Pause
  is not offered either (the built-in skins hide it, and one asked for anyway does
  nothing). A retired entry still listed for its cached copies, or one that needs consent,
  is refused.
- **`runtimes.prune`, `renderers.prune`.** Linux. Core is asked exactly as the CLI asks it:
  `unused` is `gogo runtimes prune --unused` (or `renderers`), old versions of tools
  included, and a listed id is `gogo runtimes prune <id>`, which removes every cached
  version of it, unless a game, snapshot or override file uses any of them, and then none.
  So no version a game could roll back to is removed. The card lists each directory
  removed with its size, what is kept and why, and Steam builds left in place, and warns
  when the newest cached version of the default runtime goes, as the next set-up downloads
  it again. With nothing to remove, an error says why. It is refused while a set-up, build,
  update or install is queued or running or a game is starting, and while a game's drive is
  not there. The run plans once more, and removes nothing if that differs from the card. It
  runs as a `remove` job that can't be stopped.
- **The runtime store** takes no lock of its own (#653). In the app, an install or a prune
  holds it alone, and set-ups, builds, Comet changes and updates share it, so they wait for each
  other. A `gogo` command running at the same time is not covered, nor is a set-up that
  runs inside a game's launcher.
- **`doctor.stop_leftovers`.** Linux, for the processes the doctor's `processes` check
  warns about; the built-in skins show the button only then. Refused while the game's
  launcher or a one-off run lives, and as other actions of a busy game. The card names
  each process by name and pid, and confirming plans again. Only those are signalled,
  each through a pidfd opened before checking that the pid still has the same start time
  and is still in the prefix: TERM, five seconds, then KILL, unless the
  game was started in those seconds, when nothing is killed. Until it is done the game
  counts as starting. Processes that stay are reported by pid, and the game's doctor
  runs again.

## 8. Skin dev mode

- **`gogo-gui --dev <skin dir>`:**
  - watches the skin folder (notify) and re-loads it on change;
  - shows validator diagnostics in an app-owned panel;
  - adds an inspector that shows each node's bindings and their current values.
- **Data.** Dev mode runs on `CoreBackend`, or on fixture data with `--fixture`.
- **`gogo-gui --check-skin <dir>`** validates without a window, for skin authors and CI.
  Exit 0: no errors (warnings allowed); 1: a skin or route error; 2: bad usage.
- **`gogo-gui --render-png <out> [--route R] [--scale N] [--skin <dir|name>]`** draws a route on
  fixture data without a window, on vello_cpu, at 960×600 logical px (the golden images).
  It draws what the window draws: the `shell`, with the route in its outlet and the shell's
  padding around it. `--route shell` (the default) is the page the fixture data starts on;
  naming a route goes there first, and `game` is the fixture's game.

As built (PR E4):

- `--fixture` and `--render-png` need the binary's `fixture` feature, which a normal
  build leaves off with all the fictional data. Without `--fixture` the window runs on
  `CoreBackend` (PR F1).
- A reload takes the new skin only if it loads with no errors and its routes bind.
  Otherwise the last good skin stays, and the errors are listed over it. App-widget
  content is not built yet.
- In fixture mode the queue a skin shows is the fixture's: the model's job table is empty
  without an engine.
- A skin's own asset files are not decoded yet.

As built (input and AccessKit wiring):

- The shell translates winit events into `gogo-ui-interact`'s input and times them on one
  monotonic clock. `gogo-gui` owns the `Interaction` and the `A11yTree` and resolves an
  `ActionRef` against the screen the press was on.
- `ui.set` writes the skin's value; a reload keeps it where the new skin still has it.
- A frame is built as pending and becomes the one input and assistive technology act on
  only when the shell reports it presented; a skipped or failed frame changes nothing.
- The safety flow's screens are drawn as §4 "As built" says (#614).
- The error panel is an alert layer: while it is up only Esc does anything, nothing under
  it can be pressed, and assistive technology reads its lines. A route that no skin draws
  leaves the last screen in sight under it.
- Touch is not wired in; the clipboard is read only by a paste (in a dialog or the
  palette's field) and written only by copy or cut in a text field, or by
  `clipboard.copy`.
- `clipboard.copy` writes the field's value (design 26 §4.1) as one line: a line break or a
  tab is a space, other control characters and the direction embeddings, overrides and
  isolates are removed, and it is cut at the length the app itself takes from the
  clipboard (4096 bytes). An empty result writes nothing. The text is never logged, and
  there is no toast.

As built: the inspector and the problems list (G5, #548):

- **Gating.** F12 opens and closes it, only with `--dev`; it starts closed. Without
  `--dev` it opens nothing and no bind records anything. In every run `Interaction` takes
  the key as the app's and cancels a press under way, as it does for Esc and the palette
  key; one press toggles once, whatever it repeats. A skin's `key=` names single
  characters only, so no skin can take F12.
- **Placement.** An app-drawn layer docked on the right, 360 px wide and never more than
  half the window. The page is laid out in the width that is left, so the panel covers no
  control and S22 needs no rule of its own. Fixed colours; a skin can't style, hide or
  open it.
- **Content.** The selected node's key and box; what a traced bind recorded of it
  (design 27 §9.1): file and line, what is around it, `style=`, each expression with its
  current value, the names in scope, the action with its arguments, and the children left
  out; then its parents and children as buttons that select them.
- **Picking.** "Pick a node" makes the panel take all input, as a popup does: the page
  gets no press, key, shortcut, wheel or screen reader action, so a pick can't run what
  it picks. An outline follows the pointer, a click selects the element under it, and Esc
  stops. Scroll something into view before picking it. A popup, the error panel or a
  safety screen ends picking. Outside picking, the selected node is outlined. A frame is
  asked for only when the node under the pointer changes.
- **Problems.** The second button lists what is wrong or may be: the loader's findings of
  the last read, warnings included, with code, file and line and help; the routes of the
  page the default skin draws, and why; and why the folder's skin was not taken when no
  finding says so. Warnings also go to stderr at each reload. The error panel is as
  before: a broken edit blocks input until it is mended.
- **Within a second.** The watcher waits 100 ms of quiet (1 s at most) before a reload.
  The headless `reload` check times each write until the screen changes, prints it and
  fails over 3 s: debug builds with software rendering on CI are slow. The second itself is a
  host pass check.
- **Not built.** Skin menus and selects can't be inspected, the values of the data paths
  inside an expression aren't listed, and there is no export.
- **Safety.** It reads the page's bind only: no dialog, no typed text, no app widget's
  content. It is below the popup, the error panel and the safety screens, and takes no
  input while any of them is up. Its presses are numbered by `Interaction` like any
  other, and run no action. What it shows is never written to stdout, the log or a file;
  stdout says the selected node's key and file and line. With real data, the screen can
  show what the skin can: the account's name and paths, say, in a screenshot.

## 9. Where things are stored

Paths follow 06 §1 (the `dirs` crate), which lists these rows too. With `GOGO_HOME` set,
they move under it like everything else: `$GOGO_HOME/skins/`, `$GOGO_HOME/gui/` (state)
and `$GOGO_HOME/gui-cache/` (cache), so state and cache stay apart.

| What | Linux | macOS |
|---|---|---|
| Installed skins | `$XDG_DATA_HOME/gogo/skins/<name>/` | `~/Library/Application Support/gogo/skins/<name>/` |
| Per-skin UI state (design 26 §6.4), the active skin and the window's settings | `$XDG_STATE_HOME/gogo/gui/` | `~/Library/Application Support/gogo/gui/` |
| Pipeline cache, decoded covers | `$XDG_CACHE_HOME/gogo/gui/` | `~/Library/Caches/gogo/gui/` |

- Built-in skins are not in the skin folder: they are embedded (`gogo-skins`, design 24 §2)
  and load through the same loader. Each is a folder under `crates/gogo-skins/skins/`.
- **The active skin** is its name, in `active-skin` in the GUI's state folder.

### The window's settings

`gui.big_screen` and `gui.reduced_motion` are the window's own, like `gui.skin`: the engine
has no part, and no `config.toml` key.

- Each is a file in the GUI's state folder, `big-screen` and `reduced-motion`, holding
  `on` or `off`, written atomically. No file, or anything else in it, means no choice: big
  screen is off, and reduced motion follows the desktop. A choice, either way, wins over
  the desktop.
- The window adds their rows to the `settings` source (`source` is `file` once a choice is
  kept) and puts their values in `app.big_screen` and `app.reduced_motion`.
- `settings.set` takes `true` or `false`; anything else is refused with an error. A choice
  that can't be written applies for the run, with an error that says so.
- Setting a value that already stands changes no source, so no frame is drawn.
- `--fixture` reads and writes them only when `GOGO_HOME` is set, as for skins;
  `--render-png` never does.
- **The desktop's preference** (Linux) is the XDG settings portal's
  `org.freedesktop.appearance` `reduced-motion`, where `1` asks for it: read with `ReadOne`
  (`Read` on an older portal) and followed through `SettingChanged`, on a thread of its
  own, with `zbus`. No session bus, portal or key, and any other value, is no preference,
  logged only at debug level. A change wakes the window; one that says what was said before
  draws nothing. Fictional data does not read it. Reading it on macOS is not done yet.
- **Motion** (S15). Nothing the engine draws moves by itself today: the one thing that
  changes over time is the fill of a hold-to-confirm button, which is the progress of the
  user's own action and stays. Whatever adds motion (motion declarations, #749; smooth
  scrolling, #716) takes the effective value, the one in `app.reduced_motion`, and with it
  on removes transforms and loops and caps fades at 150 ms.

### The mode

- `gui.mode` is `system` (the default), `dark` or `light`. It is the window's own, with no
  `config.toml` key: a file `mode` in the GUI's state folder, written atomically. No file,
  or anything else in it, is `system`; choosing `system` writes it, so the desktop can
  always be followed again. A choice that can't be written applies for the run, with an
  error that says so. The built-in skins' settings pages and three palette entries
  ("Appearance: …", the app's, so no skin can take them away) set it.
- **What is asked of the skin:** `--mode dark|light` for this run, else a kept `dark` or
  `light`, else the desktop's preference, else nothing, which is the skin's first listed
  mode. A skin without the mode is drawn in the one it has, silently; the choice is kept
  for the next skin that has it. `--mode` also works with `--render-png`, and setting
  `gui.mode` ends it.
- **The desktop's preference** (Linux) is the settings portal's `org.freedesktop.appearance`
  `color-scheme`: `1` is dark, `2` light, anything else no preference. It is read and
  followed with the motion preference below. macOS is not read yet.
- **Switching is live.** A change to the mode drawn binds again: one frame. Route, `ui`
  values, rows, focus, scroll and typed text stay; menus, selects and the palette close;
  a safety screen is recoloured, disarmed and its dwell started again (§4). A change that
  leaves the mode drawn as it was (the desktop's, under a choice, or a skin with one mode)
  does none of that.

### Scale and big screen

Skins and app widgets lay out in logical px. One number takes them to the display:

    effective scale = the window's scale factor × the app's zoom

- The shell asks the app for a frame in the window system's logical px. The app picks its
  zoom, lays out in `window / zoom` and says the effective scale with the frame
  (`Frame::scale`). The renderers, the AccessKit root transform, wheel pixel distances and
  the input method's area all use it; nothing else knows about the zoom.
- **Input is read at the scale of the last frame that reached the display,** and the shell
  keeps the pointer in device px, so a press lands on what is under it even if the scale
  changed and the pointer has not moved since (S22).
- **Safe area.** With `gui.big_screen` on, 5% of the window is kept clear at each edge,
  for a television that cuts its picture off, and less where that would leave under
  640×400. It is layout's (`Viewport::with_safe_area`): each layer's root still fills the
  window, so backgrounds and scrims reach the edges, and what is in flow, the popups, the
  palette and the app's panels keep inside. The inspector (dev mode) does not.
- **Zoom** is 1, or with `gui.big_screen` on `min(1.75, width / 640, height / 400)` of
  what is inside the safe area, and at least 1, while the window is 640×400 or more.
  Under 640×400 in either dimension (the window's minimum size is only a hint, and a
  tiling compositor may force a smaller one) the zoom is `min(width / 640, height / 400)`
  of what is inside the safe area, below 1, and at least 0.25: the page is laid out at
  640×400 at least and the whole frame is scaled down to fit, so a table's cells never
  overrun. A size of 0 (a minimised window) is the least zoom. Past the least zoom, under
  160×100, the page is still laid out at 640×400 at least and the window shows part of it.
  The frame is cropped there, and nothing pans it: keyboard focus can land on a control
  outside the window without the view moving (the control stays in the accessibility
  tree, so a screen reader still reaches it). The UI is at a quarter of its size by then,
  and not meant to be used.
  The shell reads the pointer at the frame's scale, so a press lands on what is drawn
  under it. A safety screen that does not fit is not redrawn at 1× in such a window (that
  is for undoing a zoom above 1). The 1× fallback is laid out at 640×400 at least too, so
  a window of 1000×300 is not laid out smaller than that.
- Pages reflow and text is shaped again at the new size; nothing is stretched. Popups, the
  palette, the inspector and the app's own screens are zoomed with the page. A popup closes
  when the size changes, as for a resize.
- **A safety screen that does not fit zoomed is drawn at 1× with no safe area,** the whole
  frame with it, for as long as it does not fit. Big screen never leaves a question that
  could have been answered without it. Paging and the disabled confirm (§4) work as before
  at whichever zoom is drawn, and the change of geometry starts the screen's dwell again.
- `gogo-gui --big-screen` turns it on for one run without keeping it; setting
  `gui.big_screen` ends that.

### Choosing a skin

- The choices are the built-in skins, `default` first, then the installed ones. The window
  says which is drawn and which there are in the `gui.skin` row of the `settings` source,
  which it adds itself.
- `settings.set gui.skin` takes one of those names and nothing else: a name is a built-in
  skin's, or finds a folder in the skin folder, never a path (S3). Built-in names are looked
  up first and import refuses them, so an installed skin can't stand in for one. It is the
  window's own, not the engine's. The skin is drawn at once and the choice saved.
- **The way out** is the command palette's "Use the default skin", listed while another
  skin is drawn. The app builds the palette and Ctrl K is the app's (S19), so no skin can
  take it away. `gogo-gui --skin default` does the same for one run.
- **At start,** a chosen skin that is gone or does not load leaves Default on screen with
  an error that says why. The choice is kept.
- **Modes** are below. A skin that lacks the mode asked for is drawn in the first mode its
  manifest lists, and no route fails for it.
- **The app's own layers** (safety screens, menus, the palette, the error panel) have a dark
  and a light set of colours of their own, never a skin's (S7), and take the one of the mode
  the skin is drawn in. The inspector stays dark.
- **`--skin <name>`** draws a built-in or installed skin for one run without saving it.
  `--dev` draws its folder and takes no part in any of this.
- **Fictional data** (`--fixture`, `--render-png`) uses the skin folder and the choice only
  when `GOGO_HOME` is set.

### Importing a skin

Design 27 §10 says what a source may hold. In the window:

1. The command palette's "Import skin…". The app builds the entry; no contract action
   imports, so a skin can't (design 26 §4.10).
2. A dialog asks for the folder or `.zip` file, typed or pasted. Surrounding spaces and
   quotes are dropped and `~/` is expanded.
3. A refused source shows the app's error screen with the first findings.
4. Else a card shows the skin's name, title, version and warnings, with Install, or Replace
   and the installed version. Its default is Cancel.
5. Once installed, "Use it now?". A replaced skin that is on screen is drawn again at once.

These questions are the app's own (`Model::ask`), under the safety screens' rules (§4): one
screen at a time, seen before a press counts, Cancel and Esc free. The source is read and
installed on the UI thread; it is at most 32 MiB.

Without a window, `gogo-gui --import-skin <path> [--replace]` installs (exit 0 installed,
1 refused with the reasons on stderr, 2 usage) and `gogo-gui --list-skins` lists name,
version and title, built-in skins first and marked so. Removing a skin is deleting its
folder.
- Every file is written atomically (tmp, fsync, rename) like `state.json`.
- An unreadable cache is ignored.
- Unreadable UI state falls back to the skin's declared defaults.
