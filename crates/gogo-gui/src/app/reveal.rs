//! `env.reveal`: one secret environment value, shown in the env table for
//! [`SHOWN_FOR`] (design 25, "As built: the env table").
//!
//! The value lives here and nowhere else in the app: in a [`Secret`], which is wiped
//! when dropped. The page's tree holds an empty box in its place, and the value is set
//! over that box without the text shaper and appended to the display list. Anything
//! that could take the user's attention off it, or put something over it, masks it
//! again: [`App::mask`], called where it happens and not only when a frame is drawn.

use std::sync::Arc;
use std::time::{Duration, SystemTime};

use gogo_gui_model::{InputEvent, RevealWait, Secret};
use gogo_skin::{Mode, RevealSlot, RevealView};
use gogo_ui_interact::{LayerId, Target};
use gogo_ui_ir::NodeId;
use gogo_ui_layout::Rect;
use gogo_ui_scene::Op;
use gogo_ui_text::{MonoAlphabet, MonoText};

use super::{App, SHELL_ROUTE};
use crate::page::Screen;

/// How long a value shows, from the frame that first shows it.
pub(super) const SHOWN_FOR: Duration = Duration::from_secs(30);

/// The longest the loop sleeps while a value shows. The monotonic clock stands still
/// through a suspend, so the wall clock is looked at this often.
const LOOK_AT_CLOCK: Duration = Duration::from_secs(1);

/// The most lines of a value shown.
const MAX_LINES: u16 = 8;

/// The one value being read or shown.
pub(super) struct Reveal {
    /// The page it was asked on, and the tree key of its cell.
    page: LayerId,
    cell: String,
    game: String,
    name: String,
    source: String,
    /// The reads of `game.env` when it was asked for: another one masks it.
    reads: u64,
    /// The shell's clock at the press, which times a value no frame has shown yet.
    asked: Duration,
    state: State,
    /// What the frames it shows in must keep: the window's size and scale, and the mode.
    view: Option<((f32, f32), f64, Mode)>,
}

enum State {
    Reading(RevealWait),
    Shown {
        value: Secret,
        lines: u16,
        /// On the shell's clock; set by the first frame that shows it.
        until: Option<Duration>,
        /// The clock the deadline was last looked at.
        seen: Duration,
        since: SystemTime,
    },
}

/// A value to append to the frame being built.
pub(super) struct Drawn {
    text: MonoText,
    origin: (f64, f64),
    color: gogo_ui_ir::Color,
}

impl Drawn {
    /// Draws it over everything in the app's list so far.
    pub(super) fn push(mut self, list: &mut gogo_ui_scene::DisplayList) {
        // Moved, not copied.
        for run in std::mem::take(&mut self.text.runs) {
            list.push_glyphs(run, self.origin, self.color);
        }
    }
}

/// Whether all of `node` is in sight in a window of `size`, where it was laid out and
/// opaque: nothing above it is faded, moved off its box or cut off.
pub(super) fn plainly_shown(screen: &Screen, node: NodeId, size: (f32, f32)) -> bool {
    let mut at = Some(node);
    while let Some(id) = at {
        let Some(n) = screen.tree.get(id) else {
            return false;
        };
        if n.paint.opacity < 1.0 || n.paint.offset != (0.0, 0.0) {
            return false;
        }
        at = screen.tree.parent(id);
    }
    screen.laid.get(node).is_some_and(|placed| {
        let window = Rect::new(0.0, 0.0, f64::from(size.0), f64::from(size.1));
        within(placed.rect, placed.visible) && within(placed.rect, window)
    })
}

/// Whether `inner` is inside `outer`, with half a pixel for rounding.
fn within(inner: Rect, outer: Rect) -> bool {
    inner.x0 >= outer.x0 - 0.5
        && inner.y0 >= outer.y0 - 0.5
        && inner.x1 <= outer.x1 + 0.5
        && inner.y1 <= outer.y1 + 0.5
}

/// Whether the Reveal control of `slot` is plainly shown, inside the row of its value.
fn shown_in_its_row(screen: &Screen, slot: &RevealSlot, size: (f32, f32)) -> bool {
    // The cell is on the row's second line, the line in the row.
    let row = screen
        .tree
        .parent(slot.cell)
        .and_then(|line| screen.tree.parent(line));
    let (Some(row), Some(button)) = (row, screen.laid.get(slot.button)) else {
        return false;
    };
    plainly_shown(screen, slot.button, size)
        && screen
            .laid
            .get(row)
            .is_some_and(|row| within(button.rect, row.rect))
}

/// The Reveal control of `screen` that `target` is.
fn slot_of<'a>(screen: &'a Screen, target: &Target) -> Option<&'a RevealSlot> {
    (screen.layer().id == target.layer)
        .then(|| screen.reveals.iter().find(|r| r.button == target.node))
        .flatten()
}

impl App {
    /// Masks again whatever shows or is being read, now: the value is dropped, and its
    /// glyphs leave the list the renderer holds.
    pub(super) fn mask(&mut self) {
        if self.reveal.take().is_none() {
            return;
        }
        self.wipe_drawn();
        self.page.reveal = None;
        self.reveal_changed = true;
    }

    /// Takes the value's glyphs out of the list, wiping those nothing else holds.
    pub(super) fn wipe_drawn(&mut self) {
        let Some(from) = self.secret_from.take() else {
            return;
        };
        let from = from.min(self.list.ops.len());
        for op in self.list.ops.drain(from..) {
            if let Op::Glyphs { mut run, .. } = op
                && let Some(run) = Arc::get_mut(&mut run)
            {
                run.wipe();
            }
        }
    }

    /// Masks a value whose `game.env` has been read again: the variable may say
    /// something else now, even where the mask reads the same.
    pub(super) fn mask_if_read_again(&mut self) {
        let again = self
            .reveal
            .as_ref()
            .is_some_and(|r| self.data.env_reads(&r.game) != r.reads);
        if again {
            self.mask();
        }
    }

    /// Whether `target` is a Reveal control of the page on the display, with nothing
    /// over it.
    pub(super) fn is_reveal(&self, target: &Target) -> bool {
        let clear = self.shown.popup.is_none()
            && self.shown.dialog.is_none()
            && self.shown.panel.is_none()
            && self.popups.top().is_none()
            && self.data.modal_ticket().is_none();
        clear
            && self
                .shown
                .screen
                .as_ref()
                .is_some_and(|s| slot_of(s, target).is_some())
    }

    /// A press on a Reveal control: asks for its value, or masks the one it shows.
    pub(super) fn press_reveal(&mut self, target: &Target, event: InputEvent) {
        let Some(screen) = self.shown.screen.clone() else {
            return;
        };
        let Some(slot) = slot_of(&screen, target) else {
            return;
        };
        let Some(cell) = screen.tree.key(slot.cell) else {
            return;
        };
        let again = self.reveal.as_ref().is_some_and(|r| r.cell == cell);
        self.mask();
        // A control the user could not plainly see shows nothing.
        let size = self.shown.size;
        let over = super::inline::Overdraw::of(&screen);
        if again
            || !shown_in_its_row(&screen, slot, size)
            || !super::inline::uncovered(&screen, slot.button, &over)
        {
            return;
        }
        let game = slot.game.display();
        let reads = self.data.env_reads(&game);
        let Some(wait) = self.data.reveal(&game, &slot.name, event) else {
            return;
        };
        self.reveal = Some(Reveal {
            page: target.layer,
            cell: cell.to_owned(),
            game,
            name: slot.name.clone(),
            source: slot.source.clone(),
            reads,
            asked: self.latest,
            state: State::Reading(wait),
            view: None,
        });
        self.page.reveal = Some(RevealView {
            cell: cell.to_owned(),
            lines: None,
        });
        self.reveal_changed = true;
    }

    /// Takes the value when it has arrived. One for a row that came to say something
    /// else is dropped.
    pub(super) fn take_revealed(&mut self) {
        self.mask_if_read_again();
        let Some(reveal) = &mut self.reveal else {
            return;
        };
        let State::Reading(wait) = &reveal.state else {
            return;
        };
        let Some(answer) = wait.take() else {
            return;
        };
        match answer.filter(|found| found.source == reveal.source) {
            Some(found) => {
                reveal.state = State::Shown {
                    value: found.value,
                    lines: 1,
                    until: None,
                    seen: self.latest,
                    since: SystemTime::now(),
                };
                if let Some(view) = &mut self.page.reveal {
                    view.lines = Some(1);
                }
                self.reveal_changed = true;
            }
            None => self.mask(),
        }
    }

    /// Whether the cell of the value is still where it was asked for, and all of it in
    /// sight on `screen` in a window of `size`.
    fn in_sight(&self, screen: &Screen, size: (f32, f32)) -> bool {
        let Some(reveal) = &self.reveal else {
            return false;
        };
        let slot = screen.reveals.iter().find(|r| {
            screen.tree.key(r.cell) == Some(reveal.cell.as_str())
                && r.game.display() == reveal.game
                && r.name == reveal.name
                && r.source == reveal.source
        });
        let Some(slot) = slot.filter(|_| screen.layer().id == reveal.page) else {
            return false;
        };
        // Reading shows nothing yet, so where the cell is doesn't matter.
        if matches!(reveal.state, State::Reading(_)) {
            return true;
        }
        plainly_shown(screen, slot.cell, size)
    }

    /// Whether anything is, or is coming, over the page, or the window changed under
    /// the value.
    fn covered(&self, size: (f32, f32)) -> bool {
        let now = (size, self.pending.scale, self.page.mode());
        self.data.modal_ticket().is_some()
            || self.pending.panel.is_some()
            || self.popups.top().is_some()
            || self.inspector.is_some()
            || self
                .reveal
                .as_ref()
                .and_then(|r| r.view)
                .is_some_and(|view| view != now)
    }

    /// Checks the value against the frame about to be drawn, and sets it for the cell.
    /// Masks it if the frame may not show it. A value whose cell must grow has the
    /// page bound and laid out again, in `page`'s window.
    pub(super) fn place_revealed(
        &mut self,
        size: (f32, f32),
        page: gogo_ui_layout::Viewport,
    ) -> Option<Drawn> {
        self.reveal.as_ref()?;
        // The width settles the lines, and the lines move nothing across.
        for _ in 0..3 {
            let screen = self.pending.screen.clone();
            let Some(screen) = screen.filter(|s| !self.covered(size) && self.in_sight(s, size))
            else {
                break;
            };
            let Some(reveal) = self.reveal.as_mut() else {
                break;
            };
            reveal.view = Some((size, self.pending.scale, self.page.mode()));
            let State::Shown { value, lines, .. } = &mut reveal.state else {
                return None;
            };
            let slot = screen
                .reveals
                .iter()
                .find(|r| screen.tree.key(r.cell) == Some(reveal.cell.as_str()));
            let Some((slot, placed)) = slot.and_then(|s| Some((s, screen.laid.get(s.cell)?)))
            else {
                break;
            };
            let content = placed.content;
            if self.alphabet.is_none() {
                self.alphabet = MonoAlphabet::new(&mut self.page.fonts);
            }
            // Without the face there is nothing to show it with.
            let Some(alphabet) = &self.alphabet else {
                break;
            };
            let text = alphabet.set(
                value.expose(),
                slot.size,
                slot.line,
                content.width() as f32,
                MAX_LINES,
            );
            if text.lines == *lines {
                return Some(Drawn {
                    text,
                    origin: (content.x0, content.y0),
                    color: slot.color,
                });
            }
            *lines = text.lines;
            if let Some(view) = &mut self.page.reveal {
                view.lines = Some(text.lines);
            }
            let scrolled = Some(&self.interaction);
            match self
                .page
                .screen(&mut self.data, SHELL_ROUTE, page, scrolled)
            {
                Ok(screen) => self.pending.screen = Some(std::rc::Rc::new(screen)),
                Err(_) => break,
            }
        }
        // Not to be shown: mask, and bind the mask again.
        self.mask();
        let scrolled = Some(&self.interaction);
        if let Ok(screen) = self
            .page
            .screen(&mut self.data, SHELL_ROUTE, page, scrolled)
        {
            self.pending.screen = Some(std::rc::Rc::new(screen));
        }
        None
    }

    /// Starts the 30 s with the frame, presented at `at`, that shows the value.
    pub(super) fn revealed_presented(&mut self, at: Duration) {
        let shows = self.secret_from.is_some();
        if let Some(Reveal {
            state: State::Shown {
                until, seen, since, ..
            },
            ..
        }) = &mut self.reveal
            && shows
        {
            if until.is_none() {
                *until = at.checked_add(SHOWN_FOR);
                *since = SystemTime::now();
            }
            *seen = at;
        }
        self.expire(at);
    }

    /// Masks a value whose time is up at `at`, by either clock. Whether it did. One no
    /// frame has shown is timed from the press.
    pub(super) fn expire(&mut self, at: Duration) -> bool {
        let Some(Reveal {
            asked,
            state: State::Shown {
                until, seen, since, ..
            },
            ..
        }) = &mut self.reveal
        else {
            return false;
        };
        *seen = at;
        let end = until.unwrap_or_else(|| asked.saturating_add(SHOWN_FOR));
        let up = at >= end || since.elapsed().map_or(true, |gone| gone >= SHOWN_FOR);
        if up {
            self.mask();
        }
        up
    }

    /// When the shell should look at the clock again.
    pub(super) fn reveal_deadline(&self) -> Option<Duration> {
        match &self.reveal {
            Some(Reveal {
                asked,
                state: State::Shown { until, seen, .. },
                ..
            }) => {
                let end = until.unwrap_or_else(|| asked.saturating_add(SHOWN_FOR));
                Some(end.min(seen.saturating_add(LOOK_AT_CLOCK)))
            }
            _ => None,
        }
    }
}

// What the sentinel scan over the real core reads; it runs on Linux alone.
#[cfg(all(test, target_os = "linux"))]
impl App {
    /// The glyph ids of the whole display list, in the order drawn.
    pub(crate) fn list_glyphs(&self) -> Vec<u32> {
        glyph_ids(&self.list.ops)
    }

    /// Where in [`list_glyphs`](Self::list_glyphs) the value shown starts.
    pub(crate) fn secret_start(&self) -> Option<usize> {
        self.secret_from
            .map(|from| glyph_ids(&self.list.ops[..from]).len())
    }

    /// The page's layout, printed: it holds every text laid out.
    pub(crate) fn laid_debug(&self) -> String {
        format!("{:?}", self.shown.screen.as_ref().map(|s| &s.laid))
    }

    pub(crate) fn data_for_test(&mut self) -> &mut crate::data::Data {
        &mut self.data
    }
}

#[cfg(all(test, target_os = "linux"))]
fn glyph_ids(ops: &[Op]) -> Vec<u32> {
    ops.iter()
        .filter_map(|op| match op {
            Op::Glyphs { run, .. } => Some(run),
            _ => None,
        })
        .flat_map(|run| run.glyphs.iter().map(|g| g.id))
        .collect()
}

#[cfg(test)]
mod tests {
    use std::fs;

    use gogo_gui_model::{Revealed, Secret};
    use gogo_ui_interact::Key;
    use gogo_ui_scene::Op;
    use gogo_ui_shell::accesskit::{Action, ActionRequest, Role, TreeId};
    use gogo_ui_shell::{Input, ShellApp};

    use super::super::dev::copy_of_default;
    use super::super::tests::at;
    use super::*;
    use crate::data::Data;

    /// Wide and high enough for the whole table.
    const BIG: (f32, f32) = (1600.0, 1000.0);

    /// The fictional value the fake engine reveals.
    const VALUE: &str = "fictional-value-not-a-real-token";

    const REVEAL: &str = "Reveal EXAMPLE_API_TOKEN";

    fn frame(app: &mut App, ms: u64) {
        app.draw_window(BIG, 1.0);
        app.show(at(ms));
    }

    fn fixture_app(dev: Option<&std::path::Path>) -> App {
        let data = Data::fixture(|| {}).expect("fixture data");
        let mut app = App::new(dev, data).expect("the built-in skin");
        frame(&mut app, 0);
        app
    }

    fn press(app: &mut App, label: &str, ms: u64) {
        let tree = app.accessibility_tree();
        let (id, _) = tree
            .nodes
            .iter()
            .rfind(|(_, n)| {
                matches!(n.role(), Role::Button | Role::Tab | Role::MenuItem)
                    && n.label() == Some(label)
            })
            .unwrap_or_else(|| panic!("no button {label}"));
        let request = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        };
        app.accessibility_action(request, at(ms));
        frame(app, ms);
    }

    fn heard(app: &mut App, label: &str) -> bool {
        let tree = app.accessibility_tree();
        tree.nodes
            .iter()
            .any(|(_, n)| n.label() == Some(label) || n.value() == Some(label))
    }

    /// Whether the value's glyphs are at the end of the list.
    fn shows(app: &App) -> bool {
        let Some(from) = app.secret_from else {
            return false;
        };
        let drawn = &app.list.ops[from..];
        assert!(drawn.iter().all(|op| matches!(op, Op::Glyphs { .. })));
        !drawn.is_empty()
    }

    fn revealed() -> App {
        let mut app = fixture_app(None);
        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app), "not shown");
        app
    }

    #[track_caller]
    fn masked(app: &App) {
        assert!(app.reveal.is_none(), "still held");
        assert!(app.secret_from.is_none(), "still drawn");
        assert!(app.page.reveal.is_none(), "still has room");
    }

    #[test]
    fn a_value_shows_on_its_cell_only_and_ends_after_thirty_seconds() {
        let mut app = fixture_app(None);
        let before = app.list.ops.len();
        assert_eq!(app.next_deadline(), None);
        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app));
        assert!(app.list.ops.len() > before);
        assert!(heard(&mut app, "value shown on screen"));
        assert!(heard(&mut app, "Hide EXAMPLE_API_TOKEN"));
        let told = format!("{:?}{}", app.accessibility_tree(), app.dump());
        assert!(!told.contains(VALUE), "{told}");
        assert!(app.copied().is_none());
        // Nothing is drawn while it shows: the clock is looked at, that is all.
        let next = app.next_deadline().expect("a deadline");
        assert!(next <= at(2_000), "{next:?}");
        for ms in [2_000, 15_000, 30_999] {
            assert!(!app.timer(at(ms)), "{ms}");
            assert!(shows(&app), "{ms}");
        }
        assert_eq!(app.next_deadline(), Some(at(31_000)));
        assert!(app.timer(at(31_000)));
        // Gone from the list the renderer holds, before any new frame.
        masked(&app);
        assert_eq!(app.next_deadline(), None);
        frame(&mut app, 31_001);
        assert!(heard(&mut app, REVEAL));
    }

    #[test]
    fn hide_masks_it_and_so_does_cancel_before_it_arrives() {
        let mut app = revealed();
        press(&mut app, "Hide EXAMPLE_API_TOKEN", 2_000);
        masked(&app);
        assert!(heard(&mut app, REVEAL));

        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 3_000);
        assert!(!shows(&app));
        press(&mut app, "Stop revealing EXAMPLE_API_TOKEN", 4_000);
        masked(&app);
        let (_, reply) = app.data.backend_mut().held_reveals.remove(0);
        assert!(reply.is_abandoned());
    }

    #[test]
    fn a_value_for_a_row_that_changed_is_dropped() {
        let mut app = fixture_app(None);
        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 1_000);
        let (name, reply) = app.data.backend_mut().held_reveals.remove(0);
        assert_eq!(name, "EXAMPLE_API_TOKEN");
        reply.send(Some(Revealed {
            value: Secret::new(VALUE),
            // The row says `override`.
            source: "renderer",
        }));
        app.wake();
        frame(&mut app, 2_000);
        masked(&app);
    }

    #[test]
    fn a_long_value_wraps_and_its_row_grows_to_eight_lines_at_most() {
        let mut app = fixture_app(None);
        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 1_000);
        let (_, reply) = app.data.backend_mut().held_reveals.remove(0);
        reply.send(Some(Revealed {
            value: Secret::new("x".repeat(2_000)),
            source: "override",
        }));
        app.wake();
        frame(&mut app, 2_000);
        assert!(shows(&app));
        // Eight lines at most, how much is left out among them.
        let from = app.secret_from.expect("drawn");
        let lines = app.list.ops.len() - from;
        assert!(lines <= 8 && lines > 6, "{lines}");
        let screen = app.shown.screen.clone().expect("a screen");
        let slot = &screen.reveals[0];
        let cell = screen.laid.rect(slot.cell).expect("laid out");
        assert!(cell.height() >= f64::from(slot.line) * lines as f64);
    }

    #[test]
    fn another_read_of_the_env_masks_it_even_when_it_reads_the_same() {
        let mut app = revealed();
        let (_, slot) = app
            .data
            .backend()
            .subscriptions
            .iter()
            .find(|(key, _)| key.name() == "game.env")
            .cloned()
            .expect("subscribed");
        // The same rows: a secret written again reads as the same mask.
        let rows = gogo_skin::expr::Scope::call(
            &app.data.scope(),
            "game.env",
            &[&gogo_contract::Value::str("1")],
        )
        .expect("known")
        .expect("read");
        slot.set(rows);
        app.wake();
        masked(&app);
    }

    #[test]
    fn a_value_no_frame_shows_still_has_a_deadline() {
        let mut app = fixture_app(None);
        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 1_000);
        let (_, reply) = app.data.backend_mut().held_reveals.remove(0);
        reply.send(Some(Revealed {
            value: Secret::new(VALUE),
            source: "override",
        }));
        // It arrives, and no frame follows.
        app.wake();
        assert!(app.reveal.is_some());
        let next = app.next_deadline().expect("a deadline");
        assert!(next <= at(31_000), "{next:?}");
        assert!(!app.timer(at(30_999)));
        assert!(app.timer(at(31_000)));
        masked(&app);
    }

    #[test]
    fn another_skin_a_menu_a_select_and_a_panel_mask_it() {
        use gogo_gui_model::{InputEvent, Invocation};

        // `settings.set gui.skin`, as the settings page asks it.
        let mut app = revealed();
        let spec = gogo_contract::actions::action("settings.set").expect("settings.set");
        let go = Invocation::new(spec)
            .arg("key", gogo_contract::Value::str("gui.skin"))
            .arg("value", gogo_contract::Value::str("slab"));
        app.data.invoke(&go, InputEvent(1_000_000));
        app.effects();
        masked(&app);

        for control in ["More", "Renderer"] {
            let mut app = revealed();
            let tree = app.accessibility_tree();
            let (id, _) = tree
                .nodes
                .iter()
                .find(|(_, n)| n.label() == Some(control))
                .unwrap_or_else(|| panic!("no {control}"));
            let request = ActionRequest {
                action: Action::Click,
                target_tree: TreeId::ROOT,
                target_node: *id,
                data: None,
            };
            app.accessibility_action(request, at(2_000));
            assert!(app.popups.top().is_some(), "{control}: no popup");
            masked(&app);
        }

        // The error panel; the loading one is the same layer.
        let mut app = revealed();
        app.problems.push("made up".to_owned());
        frame(&mut app, 2_000);
        assert!(app.shown.panel.is_some());
        masked(&app);
    }

    #[test]
    fn a_reveal_still_being_read_dies_with_the_page() {
        let mut app = fixture_app(None);
        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 1_000);
        press(&mut app, "Library", 2_000);
        masked(&app);
        let (_, reply) = app.data.backend_mut().held_reveals.remove(0);
        assert!(reply.is_abandoned());
        reply.send(Some(Revealed {
            value: Secret::new(VALUE),
            source: "override",
        }));
        app.wake();
        frame(&mut app, 3_000);
        masked(&app);
    }

    #[test]
    fn a_control_not_plainly_shown_reveals_nothing() {
        for faded in [
            "style \"env-table.row\" { opacity 0.5 }",
            "style \"env-table.frame\" { opacity 0 }",
            "style \"env-table.row\" { offset 600 0 }",
        ] {
            let (_dir, skin) = copy_of_default();
            let path = skin.join("styles.kdl");
            let styles = fs::read_to_string(&path).expect("the styles");
            // The built-in skin styles these parts: take its own away first.
            let part = faded.split('"').nth(1).expect("a name");
            let kept: Vec<&str> = styles
                .lines()
                .filter(|l| !l.starts_with(&format!("style \"{part}\"")))
                .collect();
            fs::write(&path, format!("{}\n{faded}\n", kept.join("\n"))).expect("a write");
            let mut app = fixture_app(Some(&skin));
            assert!(app.problems.is_empty(), "{:?}", app.problems);
            press(&mut app, REVEAL, 1_000);
            assert!(app.reveal.is_none(), "{faded}");
            assert!(app.secret_from.is_none(), "{faded}");
        }
    }

    #[test]
    fn whatever_takes_the_attention_or_covers_it_masks_it_at_once() {
        type Trigger = (&'static str, fn(&mut App));
        let triggers: [Trigger; 9] = [
            ("focus loss", |app| {
                app.input(Input::FocusLost, at(2_000));
            }),
            ("occlusion", |app| {
                app.occluded();
            }),
            ("closing the window", |app| {
                app.close_requested();
            }),
            ("another tab", |app| press(app, "Builds", 2_000)),
            ("another route", |app| press(app, "Library", 2_000)),
            ("a dialog", |app| press(app, "Add a variable", 2_000)),
            ("a row's menu", |app| {
                press(app, "Actions for DXVK_HUD", 2_000);
            }),
            ("a skin reload", |app| {
                app.files_changed();
            }),
            ("another control", |app| press(app, "Verify files", 2_000)),
        ];
        for (what, trigger) in triggers {
            let mut app = revealed();
            trigger(&mut app);
            assert!(app.reveal.is_none(), "{what}: still held");
            assert!(app.secret_from.is_none(), "{what}: still drawn");
        }
    }

    #[test]
    fn the_palette_the_inspector_the_mode_and_the_size_mask_it() {
        let mut app = revealed();
        app.input(
            Input::KeyDown {
                key: Key::Char('k'),
                // The palette's own modifier: Cmd on macOS, Ctrl elsewhere.
                mods: gogo_ui_interact::Modifiers {
                    ctrl: !cfg!(target_os = "macos"),
                    meta: cfg!(target_os = "macos"),
                    ..Default::default()
                },
                repeat: false,
            },
            at(2_000),
        );
        masked(&app);

        let mut app = revealed();
        app.set_mode("light");
        frame(&mut app, 2_000);
        masked(&app);

        let mut app = revealed();
        app.draw_window((1650.0, 1000.0), 1.0);
        masked(&app);

        let mut app = revealed();
        app.draw_window(BIG, 2.0);
        masked(&app);

        let mut app = revealed();
        app.inspector = Some(crate::inspector::Inspector::new());
        frame(&mut app, 2_000);
        masked(&app);
    }

    #[test]
    fn a_safety_screen_that_arrives_by_itself_masks_it_before_a_frame() {
        let mut app = revealed();
        app.data
            .failures()
            .report(gogo_gui_model::ErrorView::failed("Made up", "made up"));
        app.wake();
        masked(&app);
    }

    #[test]
    fn a_value_scrolled_out_of_sight_is_masked() {
        let (_dir, skin) = copy_of_default();
        // A page long enough to scroll the table off the window.
        let route = skin.join("routes/game.kdl");
        let text = fs::read_to_string(&route).expect("the game route");
        let after = "card title=\"Snapshots";
        assert!(text.contains(after));
        let long = format!("column h=2000 {{ text \"tail\" }}\n{after}");
        fs::write(&route, text.replacen(after, &long, 1)).expect("a write");
        let mut app = fixture_app(Some(&skin));
        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app), "not shown");
        app.input(Input::PointerMoved { x: 400.0, y: 500.0 }, at(2_000));
        app.input(
            Input::Wheel {
                x: 400.0,
                y: 500.0,
                dy: 5_000.0,
            },
            at(2_001),
        );
        frame(&mut app, 2_002);
        masked(&app);
    }
}
