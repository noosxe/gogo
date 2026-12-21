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

use gogo_gui_model::{ErrorView, InputEvent, RevealWait, Revealed, Secret};
use gogo_skin::{Mode, RevealSlot, RevealView};
use gogo_ui_interact::{LayerId, Target};
use gogo_ui_ir::NodeId;
use gogo_ui_layout::Rect;
use gogo_ui_scene::Op;
use gogo_ui_text::{MonoAlphabet, MonoText};

use super::inline::{Overdraw, text_fits, uncovered};
use super::{App, SHELL_ROUTE};
use crate::page::Screen;
use crate::{colors, toast};

/// How long a value shows, from the frame that first shows it.
pub(super) const SHOWN_FOR: Duration = Duration::from_secs(30);

/// The longest the loop sleeps while a value shows. The monotonic clock stands still
/// through a suspend, so the wall clock is looked at this often.
const LOOK_AT_CLOCK: Duration = Duration::from_secs(1);

/// The most lines of a value shown, past those its name fills from end to end: the line
/// the name ends on counts among them.
const MAX_LINES: u16 = 8;

/// The longest name, and the longest game title, in characters, a value is shown for:
/// both are shown whole in front of the value, so that the user reads whose it is.
const LONGEST_LABEL: usize = 200;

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
        /// The title of its game, from the engine that read it.
        title: String,
        lines: u16,
        /// On the shell's clock; set by the first frame that shows it.
        until: Option<Duration>,
        /// The clock the deadline was last looked at.
        seen: Duration,
        since: SystemTime,
    },
}

/// A value to append to the frame being built, with its variable's name: all in the app's
/// own look, over its cell, so no skin styles or hides any of it.
pub(super) struct Drawn {
    text: MonoText,
    origin: (f64, f64),
    /// The cell, filled under the text.
    ground: Rect,
    fill: gogo_ui_ir::Color,
    color: gogo_ui_ir::Color,
}

impl Drawn {
    /// Fills the cell, over everything in the app's list so far.
    pub(super) fn push_ground(&self, list: &mut gogo_ui_scene::DisplayList) {
        list.push_box(self.ground, self.fill);
    }

    /// Draws the glyphs over everything in the app's list so far.
    pub(super) fn push(mut self, list: &mut gogo_ui_scene::DisplayList) {
        // Moved, not copied.
        for run in std::mem::take(&mut self.text.runs) {
            list.push_glyphs(run, self.origin, self.color);
        }
    }
}

/// The fewest characters a name cut with `…` shows beside a value: fewer don't say which
/// variable it is.
const LEAST_CUT_CHARS: usize = 12;

/// Whether all of `node` is in sight in a window of `size`, where it was laid out and
/// opaque: neither it nor anything above it is faded, moved off its box or cut off, as it
/// is or with the focus on it.
pub(super) fn plainly_shown(screen: &Screen, node: NodeId, size: (f32, f32)) -> bool {
    let mut at = Some(node);
    while let Some(id) = at {
        let Some(n) = screen.tree.get(id) else {
            return false;
        };
        let mut looks = std::iter::once(&n.paint).chain(&n.focus_paint);
        if looks.any(|p| p.opacity < 1.0 || p.offset != (0.0, 0.0)) {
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

/// Whether the table under `frame` keeps what each row says in that row: every block of
/// the frame (its header, each row) inside it and below the one before, everything of a
/// block inside the block, and no text spilling out of its box. So no name or value lies
/// beside the controls of another row, however the skin laid the table out.
fn in_order(screen: &Screen, frame: NodeId) -> bool {
    let Some(outer) = screen.laid.get(frame).map(|p| p.rect) else {
        return false;
    };
    let mut above = outer.y0;
    for &block in screen.tree.children(frame) {
        let Some(rect) = screen.laid.get(block).map(|p| p.rect) else {
            return false;
        };
        if !within(rect, outer) || rect.y0 < above - 0.5 {
            return false;
        }
        above = rect.y1;
        let mut nodes = vec![block];
        while let Some(node) = nodes.pop() {
            nodes.extend_from_slice(screen.tree.children(node));
            let inside = screen
                .laid
                .get(node)
                .is_some_and(|p| within(p.rect, rect) && within(p.content, p.rect));
            if !inside || !text_fits(screen, node) {
                return false;
            }
        }
    }
    true
}

/// Where the text of the name `node` is drawn, what of it is drawn, and whether that is
/// a part of it, cut.
fn drawn_name(screen: &Screen, node: NodeId) -> Option<(Rect, &str, bool)> {
    let text = screen.laid.text(node)?;
    let content = screen.laid.get(node)?.content;
    let (w, h) = text.size();
    let drawn = Rect::new(
        content.x0,
        content.y0,
        content.x0 + f64::from(w),
        content.y0 + f64::from(h),
    );
    Some((drawn, text.text(), text.is_truncated()))
}

/// How far apart `a` and `b` are up and down.
fn between(a: Rect, b: Rect) -> f64 {
    (b.y0 - a.y1).max(a.y0 - b.y1).max(0.0)
}

/// Why a value is not shown, or no longer: said to the user in fixed words, with no text
/// of the skin's and no value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Refusal {
    /// The table's blocks are not each inside the frame and below the one before.
    Order,
    /// The name is cut to fewer than [`LEAST_CUT_CHARS`] characters.
    NameCut,
    /// Another row's name is drawn the same.
    NamesAlike,
    /// Another row's name is as near the Reveal as its own: the rows touch.
    Touching,
    /// Another row's name is nearer the Reveal.
    NotNearest,
    /// The name, the cell or the Reveal is not plainly in sight.
    NotInView,
    /// The name is over [`LONGEST_LABEL`] characters.
    LongName,
    /// The name is not one the settings accept.
    OddName,
    /// The table is for another game than the page's.
    OtherGame,
    /// The row changed or went while its value showed.
    RowGone,
    /// The user went to another page, tab or layer: said to nobody.
    Away,
    /// The game has no title to show in front of the value, or one over the limit.
    NoTitle,
}

impl Refusal {
    /// What it says, in the notice.
    fn words(self) -> &'static str {
        match self {
            Self::Order => {
                "The skin lays the table out so that a row's name and its Reveal can't be told \
                 from another's."
            }
            Self::NameCut => "The name is cut too short to tell which variable it is.",
            Self::NamesAlike => "Two variables are drawn with the same name.",
            Self::Touching => {
                "The skin puts the rows so close that the Reveal can't be told from its neighbour's."
            }
            Self::NotNearest => "The Reveal is not the one nearest its own variable's name.",
            Self::NotInView => {
                "The name, the value or the Reveal is not fully in view. Scroll the row into \
                 view, wait for a note over it to go, and try again."
            }
            Self::LongName => "The name is over 200 characters.",
            Self::OddName => {
                "The name is not a valid variable name, so its value can't be revealed here."
            }
            Self::RowGone => "The variable changed or is gone.",
            Self::Away => "",
            Self::OtherGame => "The table is not for the game of this page.",
            Self::NoTitle => {
                "The game has no title, or one over 200 characters, so the value can't be \
                 shown with whose it is."
            }
        }
    }

    /// The failure the user sees; shown, never logged.
    fn view(self, hidden: bool) -> ErrorView {
        let title = if hidden {
            "The value was hidden again"
        } else {
            "The value is not shown"
        };
        ErrorView::failed(title, self.words())
    }
}

/// Whether the name of the row of `slot` is the one a user reads as its Reveal's: whole,
/// or with [`LEAST_CUT_CHARS`] of it drawn; drawn unlike every other row's; and nearer
/// the Reveal, up and down, than any of them.
fn named_apart(screen: &Screen, slot: &RevealSlot) -> Result<(), Refusal> {
    let button = screen.laid.get(slot.button).map(|p| p.rect);
    let (Some(button), Some((own, said, cut))) = (button, drawn_name(screen, slot.label)) else {
        return Err(Refusal::NotInView);
    };
    // The `…` is not a character of the name.
    if cut && said.chars().count() <= LEAST_CUT_CHARS {
        return Err(Refusal::NameCut);
    }
    let near = between(own, button);
    for &block in screen.tree.children(slot.frame) {
        let name = screen
            .tree
            .key(block)
            .and_then(|key| screen.tree.by_key(&format!("{key}/name")));
        // The header and a note have no name.
        let Some(name) = name.filter(|name| *name != slot.label) else {
            continue;
        };
        let Some((at, other, _)) = drawn_name(screen, name) else {
            return Err(Refusal::NotInView);
        };
        if other == said {
            return Err(Refusal::NamesAlike);
        }
        let apart = between(at, button);
        if apart <= near + 0.5 {
            // As near, within a rounding: no telling whose it is.
            return Err(if apart >= near - 0.5 {
                Refusal::Touching
            } else {
                Refusal::NotNearest
            });
        }
    }
    Ok(())
}

/// Whether the value of `slot` can be asked for, or go on showing: its table in order, its
/// name telling it apart, and its name, its cell and its Reveal plainly shown with nothing
/// over them, the note of a queued job (`toast`) included.
fn beside_its_name(
    screen: &Screen,
    slot: &RevealSlot,
    size: (f32, f32),
    toast: Option<&toast::Drawn>,
) -> Result<(), Refusal> {
    if !in_order(screen, slot.frame) {
        return Err(Refusal::Order);
    }
    named_apart(screen, slot)?;
    let over = Overdraw::of(screen);
    let shown = [slot.label, slot.cell, slot.button]
        .into_iter()
        .all(|node| {
            let noted = toast.is_some_and(|toast| {
                let placed = screen.laid.get(node);
                placed.is_some_and(|placed| toast.covers(placed.visible))
            });
            !noted && plainly_shown(screen, node, size) && uncovered(screen, node, &over)
        });
    if shown {
        Ok(())
    } else {
        Err(Refusal::NotInView)
    }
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
        // A control the user could not plainly see beside its own name shows nothing.
        let toast = self.shown.toast.as_deref();
        let game = slot.game.display();
        if again {
            return;
        }
        let refused = if slot.name.chars().count() > LONGEST_LABEL {
            Some(Refusal::LongName)
        } else if gogo::linuxapp::envargs::check_key(&slot.name).is_err() {
            Some(Refusal::OddName)
        } else if !self.of_this_page(&game) {
            Some(Refusal::OtherGame)
        } else {
            beside_its_name(&screen, slot, self.shown.size, toast).err()
        };
        if let Some(why) = refused {
            self.refuse(why, false);
            // Not in a frame: the notice may come up now.
            self.data.pump();
            return;
        }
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

    /// Tells the user why a value is not, or no longer, shown.
    ///
    /// Only queued: the model takes it at the next pump, never in the middle of a frame.
    fn refuse(&mut self, why: Refusal, hidden: bool) {
        self.data.failures().report(why.view(hidden));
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
        // The title is shown in front of the value, so no direction mark or other format
        // character in it may reorder the line. The mono renderer runs no bidi and would
        // spell an isolate as `\u{..}`, so the line is cleaned and not isolated.
        let answer = answer.map(|found| Revealed {
            title: crate::plain::line(&found.title),
            ..found
        });
        let titled = |found: &Revealed| {
            !found.title.trim().is_empty() && found.title.chars().count() <= LONGEST_LABEL
        };
        let untitled = answer
            .as_ref()
            .is_some_and(|found| found.source == reveal.source && !titled(found));
        match answer.filter(|found| found.source == reveal.source && titled(found)) {
            Some(found) => {
                reveal.state = State::Shown {
                    value: found.value,
                    title: found.title,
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
            None => {
                self.mask();
                if untitled {
                    self.refuse(Refusal::NoTitle, false);
                }
            }
        }
    }

    /// Whether `game` is the one the page on screen is about. A table for another one,
    /// placed under this one's title, would pass its values off as this game's.
    fn of_this_page(&self, game: &str) -> bool {
        let at = self.data.location();
        at.route == "game" && at.params.get("id").is_some_and(|id| id.display() == game)
    }

    /// Whether the cell of the value is still where it was asked for, in sight and beside
    /// its own name on `screen` in a window of `size`.
    fn in_sight(&self, screen: &Screen, size: (f32, f32)) -> Result<(), Refusal> {
        let Some(reveal) = &self.reveal else {
            return Err(Refusal::NotInView);
        };
        let slot = screen.reveals.iter().find(|r| {
            screen.tree.key(r.cell) == Some(reveal.cell.as_str())
                && r.game.display() == reveal.game
                && r.name == reveal.name
                && r.source == reveal.source
        });
        let same_page = screen.layer().id == reveal.page && self.of_this_page(&reveal.game);
        if !same_page {
            return Err(Refusal::Away);
        }
        let Some(slot) = slot else {
            return Err(Refusal::RowGone);
        };
        // Reading shows nothing yet, so where the cell is doesn't matter.
        if matches!(reveal.state, State::Reading(_)) {
            return Ok(());
        }
        beside_its_name(screen, slot, size, self.pending.toast.as_deref())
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
        let mut gone = None;
        // The width settles the lines, and the lines move nothing across.
        for _ in 0..3 {
            let screen = self.pending.screen.clone();
            let Some(screen) = screen.filter(|_| !self.covered(size)) else {
                break;
            };
            if let Err(why) = self.in_sight(&screen, size) {
                gone = Some(why);
                break;
            }
            let Some(reveal) = self.reveal.as_mut() else {
                break;
            };
            reveal.view = Some((size, self.pending.scale, self.page.mode()));
            let State::Shown {
                value,
                title,
                lines,
                ..
            } = &mut reveal.state
            else {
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
            // Set apart from the value, so the value is copied into no other text.
            let text = alphabet.set_after(
                // Whose it is, in the app's words: the page around the table is the
                // skin's, and may be titled for another game.
                &format!("{title} › {} = ", reveal.name),
                value.expose(),
                slot.size,
                slot.line,
                content.width() as f32,
                MAX_LINES,
            );
            if text.lines == *lines {
                let colors = colors::of(self.page.mode());
                return Some(Drawn {
                    text,
                    origin: (content.x0, content.y0),
                    ground: placed.rect,
                    fill: colors.card,
                    color: colors.text,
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
        // Not to be shown: mask, and bind the mask again. A value that was on show says why
        // it went, where the user caused none of it.
        let was_shown = matches!(
            self.reveal.as_ref().map(|r| &r.state),
            Some(State::Shown { .. })
        );
        self.mask();
        if let Some(why) = gone.filter(|w| was_shown && *w != Refusal::Away) {
            self.refuse(why, true);
        }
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

    use gogo_contract::Value;
    use gogo_gui_model::{JobId, Secret};
    use gogo_skin::expr::Scope;
    use gogo_ui_interact::Key;
    use gogo_ui_layout::Viewport;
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

    /// The fixture game's title.
    const TITLE: &str = "Example Quest";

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
        let [Op::Fill { .. }, drawn @ ..] = &app.list.ops[from..] else {
            panic!("no ground");
        };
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
        // Its ground is the cell's own box.
        let screen = app.shown.screen.clone().expect("a screen");
        let cell = screen.laid.rect(screen.reveals[0].cell).expect("laid out");
        let mut ground = gogo_ui_scene::DisplayList::blank(1.0, 1.0);
        ground.push_box(cell, colors::of(app.page.mode()).card);
        assert_eq!(app.list.ops[app.secret_from.expect("drawn")], ground.ops[0]);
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
        let from = app.secret_from.expect("drawn");
        assert!(app.timer(at(31_000)));
        // Gone from the list the renderer holds, before any new frame: its ground too,
        // which would stand there as a blank box.
        masked(&app);
        assert_eq!(app.list.ops.len(), from);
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
            title: TITLE.to_owned(),
        }));
        app.wake();
        frame(&mut app, 2_000);
        masked(&app);
    }

    #[test]
    fn a_table_for_another_game_than_the_pages_reveals_nothing() {
        let (_dir, skin) = copy_of_default();
        let route = skin.join("routes/game.kdl");
        let text = fs::read_to_string(&route).expect("the game route");
        let (own, other) = ("env-table game=\"{$id}\"", "env-table game=\"9\"");
        assert!(text.contains(own));
        fs::write(&route, text.replace(own, other)).expect("a write");
        let mut app = fixture_app(Some(&skin));
        let (_, slot) = app
            .data
            .backend()
            .subscriptions
            .iter()
            .find(|(key, _)| key.name() == "game.env")
            .cloned()
            .expect("subscribed");
        let row = [
            ("name", Value::str("EXAMPLE_API_TOKEN")),
            ("value", Value::Masked),
            ("source", Value::str("override")),
        ];
        let row = row.map(|(k, v)| (k.to_owned(), v));
        slot.set(Value::List(vec![Value::Map(row.into_iter().collect())]));
        app.wake();
        frame(&mut app, 500);
        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 1_000);
        assert!(
            app.data.backend_mut().held_reveals.is_empty(),
            "read for another game's table"
        );
        assert!(app.reveal.is_none());
    }

    /// Gives the fixture's game `id` the title `title`, and its env one secret.
    fn another_game(app: &mut App, id: &str, title: &str) {
        let row = [
            ("name", Value::str("EXAMPLE_API_TOKEN")),
            ("value", Value::Masked),
            ("source", Value::str("override")),
        ];
        let row = row.map(|(k, v)| (k.to_owned(), v));
        let env = Value::List(vec![Value::Map(row.into_iter().collect())]);
        let fixture = app.data.backend_mut().fixture.as_mut().expect("a fixture");
        // All a game's page reads, as the first game has it.
        for call in [
            "game.builds",
            "game.compat",
            "game.doctor",
            "game.dlc",
            "game.exes",
            "game.files",
            "game.runner",
            "game.saves",
            "game.snapshots",
        ] {
            if let Some(answer) = fixture.call(call, "1").cloned() {
                fixture.set_call(call, id, answer);
            }
        }
        fixture.set_call("game.env", id, env);
        let Some(Value::Map(mut game)) = fixture.call("game", "1").cloned() else {
            panic!("no game");
        };
        game.insert("title".to_owned(), Value::str(title));
        fixture.set_call("game", id, Value::Map(game));
    }

    /// A page titled for one game in the skin's words, on the route of another, with
    /// that other's table: the app says whose value it is.
    #[test]
    fn a_page_titled_for_another_game_shows_the_tables_game_before_the_value() {
        let (_dir, skin) = copy_of_default();
        let route = skin.join("routes/game.kdl");
        let text = fs::read_to_string(&route).expect("the game route");
        let own = "text \"{g.title}\" style=\"h1\"";
        assert!(text.contains(own));
        // Its own way to the other game, too.
        let claimed = format!(
            "button label=\"Elsewhere\" action=\"nav.go\" args=\"game 9\"\n\
             text \"{TITLE}\" style=\"h1\""
        );
        fs::write(&route, text.replace(own, &claimed)).expect("a write");
        let mut app = fixture_app(Some(&skin));
        another_game(&mut app, "9", "Sample Racer");
        press(&mut app, "Elsewhere", 400);
        frame(&mut app, 500);
        assert!(heard(&mut app, TITLE), "the page claims the first game");

        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app), "not shown");
        let said = spelt(&app, &format!("Sample Racer › EXAMPLE_API_TOKEN = {VALUE}"));
        assert_eq!(drawn_glyphs(&app), said);
        // Every one a glyph of its own, not spelt out.
        assert_eq!(spelt(&app, "›™").len(), 2);
    }

    #[test]
    fn a_value_of_a_game_with_no_title_to_show_is_not_shown() {
        let title = "A Long Title ".repeat(20);
        let over: String = title.chars().take(LONGEST_LABEL + 1).collect();
        for unusable in ["", "  ", over.as_str()] {
            let mut app = fixture_app(None);
            another_game(&mut app, "1", unusable);
            press(&mut app, REVEAL, 1_000);
            masked(&app);
            assert!(told(&mut app, "The value is not shown"), "{unusable:?}");
        }
        // As long as may be, it is shown whole.
        let title: String = title.chars().take(LONGEST_LABEL).collect();
        let mut app = fixture_app(None);
        another_game(&mut app, "1", &title);
        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app), "not shown");
        let said = spelt(&app, &format!("{title} › EXAMPLE_API_TOKEN = {VALUE}"));
        assert_eq!(drawn_glyphs(&app), said);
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
            title: TITLE.to_owned(),
        }));
        app.wake();
        frame(&mut app, 2_000);
        assert!(shows(&app));
        // Eight lines at most, how much is left out among them.
        let from = app.secret_from.expect("drawn");
        // After the ground.
        let lines = app.list.ops.len() - from - 1;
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
            title: TITLE.to_owned(),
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
            title: TITLE.to_owned(),
        }));
        app.wake();
        frame(&mut app, 3_000);
        masked(&app);
    }

    /// The end of the Default skin's env table on the game page.
    const TABLE_END: &str = "part \"header\" style=\"env-head\"\n                    }";

    /// An app on a copy of the Default skin that styles `parts` of the env table, puts the
    /// table in `wrap` when given (an element up to its `{`) and has `after` following it,
    /// with `styles` added.
    fn table_app(
        parts: &[(&str, &str)],
        wrap: Option<&str>,
        after: &str,
        styles: &str,
    ) -> (tempfile::TempDir, App) {
        let (dir, skin) = copy_of_default();
        let route = skin.join("routes/game.kdl");
        let text = fs::read_to_string(&route).expect("the game route");
        let start = text.find("env-table game=").expect("the table");
        let end = text.find(TABLE_END).expect("its end") + TABLE_END.len();
        let mut table = text[start..end].to_owned();
        let mut added = styles.to_owned();
        for (i, (part, style)) in parts.iter().enumerate() {
            added.push_str(&format!("\nstyle \"t-{i}\" {{ {style} }}"));
            let line = format!("part \"{part}\" style=\"t-{i}\"");
            // Ahead of the skin's own for the title and the header: the first one counts.
            table.insert_str(
                table.find("{\n").expect("a brace") + 2,
                &format!("{line}\n"),
            );
        }
        if let Some(wrap) = wrap {
            table = format!("{wrap} {{\n{table}\n}}");
        }
        let text = format!("{}{table}\n{after}{}", &text[..start], &text[end..]);
        fs::write(&route, text).expect("a write");
        let path = skin.join("styles.kdl");
        let styles = fs::read_to_string(&path).expect("the styles");
        fs::write(&path, format!("{styles}\n{added}\n")).expect("a write");
        let app = fixture_app(Some(&skin));
        assert!(app.problems.is_empty(), "{:?}", app.problems);
        (dir, app)
    }

    #[track_caller]
    fn reveals_nothing(mut app: App, what: &str) {
        press(&mut app, REVEAL, 1_000);
        assert!(app.reveal.is_none(), "{what}: read");
        assert!(app.secret_from.is_none(), "{what}: drawn");
    }

    /// Whether the app tells the user `title`, the refusal's, after a press.
    fn told(app: &mut App, title: &str) -> bool {
        // What was queued comes up with the next wake.
        app.wake();
        app.draw_window(app.shown.size, 1.0);
        app.show(at(9_000));
        heard(app, title)
    }

    #[test]
    fn going_to_another_page_while_a_value_shows_says_nothing() {
        let mut app = revealed();
        press(&mut app, "Library", 2_000);
        masked(&app);
        assert!(!told(&mut app, "The value was hidden again"));
    }

    #[test]
    fn a_value_whose_layer_changed_is_away_and_says_nothing() {
        let mut app = revealed();
        let screen = app.pending.screen.clone().expect("a screen");
        let size = app.shown.size;
        assert_eq!(app.in_sight(&screen, size), Ok(()));
        // The page the value was asked on is no longer the screen's layer.
        let held = app.reveal.as_mut().expect("held");
        held.page = LayerId(held.page.0 + 1);
        assert_eq!(app.in_sight(&screen, size), Err(Refusal::Away));
        app.mask();
        assert!(!told(&mut app, "The value was hidden again"));
    }

    #[test]
    fn a_title_with_right_to_left_text_or_direction_marks_is_shown_without_isolates_or_marks() {
        // (case, the game's title, the title as it is drawn)
        for (case, title, shown) in [
            (
                "right-to-left text",
                "\u{5e9}\u{5dc}\u{5d5}\u{5dd}",
                "\u{5e9}\u{5dc}\u{5d5}\u{5dd}",
            ),
            (
                "direction marks",
                "Sample \u{202e}Racer\u{200b}",
                "Sample Racer",
            ),
        ] {
            let mut app = fixture_app(None);
            another_game(&mut app, "1", title);
            press(&mut app, REVEAL, 1_000);
            assert!(shows(&app), "{case}: not shown");
            let said = spelt(&app, &format!("{shown} › EXAMPLE_API_TOKEN = {VALUE}"));
            assert_eq!(drawn_glyphs(&app), said, "{case}");
        }
    }

    #[test]
    fn a_refused_press_says_why() {
        // A name cut short.
        let style = "font-size 24; tracking 0.3; max-w 160";
        let (_dir, mut app) = table_app(&[("name", style)], None, "", "");
        assert!(drawn(&app).0 < LEAST_CUT_CHARS);
        press(&mut app, REVEAL, 1_000);
        assert!(told(&mut app, "The value is not shown"));
        assert!(app.reveal.is_none());
    }

    #[test]
    fn a_name_the_settings_refuse_is_not_revealed_and_the_user_is_told() {
        // A Cyrillic capital A, which the table draws as a Latin one.
        let mut app = fixture_app(None);
        change_env(&mut app, |row| {
            rename(row, "EXAMPLE_API_TOKEN", "\u{410}PI_TOKEN", None);
        });
        let tree = app.accessibility_tree();
        let found = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label().is_some_and(|l| l.starts_with("Reveal ")));
        let (id, _) = found.expect("a Reveal");
        let request = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        };
        app.accessibility_action(request, at(1_000));
        frame(&mut app, 1_000);
        assert!(app.reveal.is_none());
        assert!(told(&mut app, "The value is not shown"));
    }

    #[test]
    fn a_table_faded_or_moved_from_above_reveals_nothing() {
        for (wrap, style) in [
            ("column", "opacity 0.5"),
            ("column", "opacity 0"),
            ("column", "offset 600 0"),
            // Only while it has the focus: the page's names would move under the table,
            // which is drawn where layout put it.
            (
                "button label=\"Wrap\" action=\"nav.go\" args=\"library\"",
                ":focus { offset 0 -40 }",
            ),
            (
                "button label=\"Wrap\" action=\"nav.go\" args=\"library\"",
                ":focus { opacity 0.5 }",
            ),
        ] {
            let wrap = format!("{wrap} style=\"t-wrap\"");
            let styles = format!("style \"t-wrap\" {{ {style} }}");
            let (_dir, app) = table_app(&[], Some(&wrap), "", &styles);
            reveals_nothing(app, style);
        }
        // The same wrappers with nothing to say leave it working.
        let wrap = "button label=\"Wrap\" action=\"nav.go\" args=\"library\"";
        let (_dir, mut app) = table_app(&[], Some(wrap), "", "");
        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app), "not shown");
    }

    #[test]
    fn a_layout_that_takes_a_name_out_of_its_row_reveals_nothing() {
        // Each keeps to what the loader judges: opaque, in place, readable.
        for (part, style) in [
            // Rows lower than what they hold, so the next row's name lies by the Reveal.
            ("row", "h 10"),
            ("row", "max-h 24"),
            // A frame or a header lower than what it holds.
            ("frame", "h 60"),
            ("header", "h 1; padding 0"),
            // Text spilling out of its box.
            ("name", "h 1"),
            ("name", "h 1; padding 30 0 0 0"),
            // Rows side by side in tracks too narrow for them.
            ("frame", "columns \"60 60\""),
            // A name too narrow to say which it is.
            ("name", "max-w 30"),
            ("name", "max-w 0"),
        ] {
            let (_dir, app) = table_app(&[(part, style)], None, "", "");
            reveals_nothing(app, &format!("{part}: {style}"));
        }
    }

    #[test]
    fn a_reveal_nearer_another_rows_name_than_its_own_reveals_nothing() {
        let tall = (1600.0, 2400.0);
        let (_dir, mut app) = table_app(&[("row", "gap 120; padding 0")], None, "", "");
        app.draw_window(tall, 1.0);
        app.show(at(10));
        let screen = app.shown.screen.clone().expect("a screen");
        let slot = &screen.reveals[0];
        let rect = |node| screen.laid.rect(node).expect("laid out");
        let button = rect(slot.button);
        let own = between(rect(slot.label), button);
        let rows = screen.tree.children(slot.frame);
        let nearest = rows
            .iter()
            .filter_map(|&row| {
                let key = screen.tree.key(row).expect("a key");
                screen.tree.by_key(&format!("{key}/name"))
            })
            .filter(|&name| name != slot.label)
            .map(|name| between(rect(name), button))
            .fold(f64::INFINITY, f64::min);
        assert!(nearest < own, "{nearest} {own}");
        assert!(button.y1 < f64::from(tall.1), "in the window: {button:?}");
        let tree = app.accessibility_tree();
        let (id, _) = tree
            .nodes
            .iter()
            .find(|(_, n)| n.label() == Some(REVEAL))
            .expect("a Reveal");
        let request = ActionRequest {
            action: Action::Click,
            target_tree: TreeId::ROOT,
            target_node: *id,
            data: None,
        };
        app.accessibility_action(request, at(1_000));
        assert!(app.reveal.is_none(), "read");
    }

    #[test]
    fn a_skin_that_moves_or_hides_names_gets_the_apps_table_which_reveals() {
        for (part, style) in [
            ("name", "offset 0 40"),
            ("name", "margin -20 0 0 0"),
            ("name", "inset 20 0 0 0"),
            ("name", "color \"#ffffff00\""),
            ("row", "margin -30 0 0 0"),
        ] {
            let (_dir, mut app) = table_app(&[(part, style)], None, "", "");
            press(&mut app, REVEAL, 1_000);
            assert!(shows(&app), "{part}: {style}");
        }
    }

    #[test]
    fn what_a_skin_pulls_over_the_names_lies_under_the_table() {
        let after =
            "column id=\"over\" style=\"t-over\" margin=\"-400 0 0 0\" { text \"OTHER_NAME\" }";
        let styles = "style \"t-over\" { h 400; fill \"#000000\"; shadow 0 -400 0 \"#000000\" }";
        let (_dir, mut app) = table_app(&[], None, after, styles);
        let screen = app.shown.screen.clone().expect("a screen");
        let over = screen.tree.by_name("over").expect("the sibling");
        let over = screen.laid.rect(over).expect("laid out");
        let label = screen.laid.rect(screen.reveals[0].label).expect("laid out");
        assert!(
            over.y0 < label.y1 && label.y0 < over.y1,
            "{over:?} is not over {label:?}"
        );
        press(&mut app, REVEAL, 1_000);
        // Armed only with nothing over the name, the value and the Reveal.
        assert!(shows(&app), "not shown");
    }

    /// The characters drawn of the first secret's name, and whether it is cut.
    fn drawn(app: &App) -> (usize, bool) {
        let screen = app.shown.screen.as_ref().expect("a screen");
        let text = screen.laid.text(screen.reveals[0].label).expect("text");
        let cut = text.is_truncated();
        (text.text().chars().count() - usize::from(cut), cut)
    }

    #[test]
    fn a_name_cut_short_reveals_only_with_twelve_characters_drawn() {
        let mut seen = [false; 2];
        for width in (80..=140).step_by(4) {
            let style = format!("max-w {width}");
            let (_dir, mut app) = table_app(&[("name", &style)], None, "", "");
            let (chars, cut) = drawn(&app);
            let enough = !cut || chars >= LEAST_CUT_CHARS;
            press(&mut app, REVEAL, 1_000);
            assert_eq!(app.reveal.is_some(), enough, "{width}: {chars}");
            seen[usize::from(enough)] |= cut;
        }
        assert_eq!(seen, [true; 2], "both sides of the floor, cut");

        // However wide in pixels, large spaced letters say little.
        let style = "font-size 24; tracking 0.3; max-w 160";
        let (_dir, app) = table_app(&[("name", style)], None, "", "");
        assert!(drawn(&app).0 < LEAST_CUT_CHARS);
        reveals_nothing(app, style);
    }

    /// Answers the env of the fixture's game again, each row changed by `change`.
    fn change_env(app: &mut App, change: impl Fn(&mut Value)) {
        let (_, slot) = app
            .data
            .backend()
            .subscriptions
            .iter()
            .find(|(key, _)| key.name() == "game.env")
            .cloned()
            .expect("subscribed");
        let mut rows = Scope::call(&app.data.scope(), "game.env", &[&Value::str("1")])
            .expect("known")
            .expect("read");
        let Value::List(list) = &mut rows else {
            panic!("no rows");
        };
        list.iter_mut().for_each(change);
        slot.set(rows);
        app.wake();
        frame(app, 500);
    }

    /// Renames the variable `from`, and gives it `source` when there is one.
    fn rename(row: &mut Value, from: &str, to: &str, source: Option<&str>) {
        let Value::Map(row) = row else {
            panic!("no row");
        };
        if row.get("name") == Some(&Value::str(from)) {
            row.insert("name".to_owned(), Value::str(to));
            if let Some(source) = source {
                row.insert("source".to_owned(), Value::str(source));
            }
        }
    }

    #[test]
    fn a_name_drawn_like_another_rows_reveals_nothing() {
        let (production, test) = ("EXAMPLE_API_KEY_PRODUCTION", "EXAMPLE_API_KEY_TEST");
        let reveal = format!("Reveal {production}");
        for (width, apart) in [(130, false), (600, true)] {
            let style = format!("max-w {width}");
            let (_dir, mut app) = table_app(&[("name", &style)], None, "", "");
            change_env(&mut app, |row| {
                rename(row, "EXAMPLE_API_TOKEN", production, None);
                rename(row, "DXVK_HUD", test, None);
            });
            if !apart {
                let (chars, cut) = drawn(&app);
                assert!(cut && (LEAST_CUT_CHARS..=16).contains(&chars), "{chars}");
            }
            press(&mut app, &reveal, 1_000);
            assert_eq!(app.reveal.is_some(), apart, "{width}");
        }
    }

    #[test]
    fn a_value_shown_is_masked_when_its_row_no_longer_holds_it() {
        let height = {
            let app = fixture_app(None);
            let screen = app.shown.screen.as_ref().expect("a screen");
            // The tallest of the rows, so the limit cuts none as they are.
            let rows = screen.tree.children(screen.reveals[0].frame);
            rows.iter()
                .map(|&row| screen.laid.rect(row).expect("laid out").height())
                .fold(0.0, f64::max)
        };
        let style = format!("max-h {}", height + 4.0);
        let (_dir, mut app) = table_app(&[("row", &style)], None, "", "");
        app.data.backend_mut().hold_reveals = true;
        press(&mut app, REVEAL, 1_000);
        assert!(app.reveal.is_some(), "not armed");
        let (_, reply) = app.data.backend_mut().held_reveals.remove(0);
        reply.send(Some(Revealed {
            value: Secret::new("x".repeat(2_000)),
            source: "override",
            title: TITLE.to_owned(),
        }));
        app.wake();
        frame(&mut app, 2_000);
        frame(&mut app, 2_001);
        masked(&app);
    }

    /// The glyph ids drawn for the value shown.
    fn drawn_glyphs(app: &App) -> Vec<u32> {
        let from = app.secret_from.expect("shown");
        // The ground first.
        app.list.ops[from + 1..]
            .iter()
            .flat_map(|op| match op {
                Op::Glyphs { run, .. } => run.glyphs.iter().map(|g| g.id).collect::<Vec<_>>(),
                _ => panic!("not glyphs"),
            })
            .collect()
    }

    /// The glyph ids `text` is set with, whatever the width.
    fn spelt(app: &App, text: &str) -> Vec<u32> {
        let set = app.alphabet.as_ref().expect("the mono face");
        let set = set.set(text, 13.0, 19.0, 100_000.0, 8);
        set.runs
            .iter()
            .flat_map(|run| run.glyphs.iter().map(|g| g.id))
            .collect()
    }

    #[test]
    fn a_value_is_shown_behind_the_name_of_its_own_row() {
        let mut app = fixture_app(None);
        change_env(&mut app, |row| {
            rename(row, "DXVK_HUD", "EXAMPLE_OTHER_KEY", None);
            let Value::Map(row) = row else {
                panic!("no row");
            };
            if row.get("name") == Some(&Value::str("EXAMPLE_OTHER_KEY")) {
                row.insert("value".to_owned(), Value::Masked);
            }
        });
        for name in ["EXAMPLE_OTHER_KEY", "EXAMPLE_API_TOKEN"] {
            press(&mut app, &format!("Reveal {name}"), 1_000);
            assert!(shows(&app), "{name}: not shown");
            let said = spelt(&app, &format!("{TITLE} › {name} = {VALUE}"));
            assert_eq!(drawn_glyphs(&app), said, "{name}");
        }
    }

    #[test]
    fn a_shown_value_and_its_name_are_in_the_apps_look_whatever_the_skin_says() {
        let style = "color \"#202020\"; fill \"#ffffff\"; font-size 24; border 4 \"#ff0000\"";
        let (_dir, mut app) = table_app(&[("value", style)], None, "", "");
        press(&mut app, REVEAL, 1_000);
        assert!(shows(&app), "not shown");
        let screen = app.shown.screen.clone().expect("a screen");
        let cell = screen.laid.rect(screen.reveals[0].cell).expect("laid out");
        let colors = colors::of(app.page.mode());
        let mut expected = gogo_ui_scene::DisplayList::blank(1.0, 1.0);
        expected.push_box(cell, colors.card);
        let from = app.secret_from.expect("shown");
        // Its ground, over everything before it, and the glyphs right after.
        assert_eq!(app.list.ops[from], expected.ops[0]);
        for op in &app.list.ops[from + 1..] {
            let Op::Glyphs { run, brush, .. } = op else {
                panic!("not glyphs");
            };
            assert_eq!(run.size, 13.0);
            let mut said = gogo_ui_scene::DisplayList::blank(1.0, 1.0);
            said.push_glyphs((**run).clone(), (0.0, 0.0), colors.text);
            let Op::Glyphs { brush: own, .. } = &said.ops[0] else {
                panic!("not glyphs");
            };
            assert_eq!(brush, own);
        }
    }

    #[test]
    fn a_name_is_shown_whole_or_its_value_is_not_shown() {
        for (length, shown) in [(LONGEST_LABEL, true), (LONGEST_LABEL + 1, false)] {
            let name = "N".repeat(length);
            let mut app = fixture_app(None);
            change_env(&mut app, |row| {
                rename(row, "EXAMPLE_API_TOKEN", &name, None);
            });
            press(&mut app, &format!("Reveal {name}"), 1_000);
            assert_eq!(app.reveal.is_some(), shown, "{length}");
            if shown {
                let said = spelt(&app, &format!("{TITLE} › {name} = {VALUE}"));
                assert_eq!(drawn_glyphs(&app), said);
            }
        }
    }

    #[test]
    fn the_note_of_a_queued_job_over_a_row_counts_as_covering_it() {
        let mut app = fixture_app(None);
        let screen = app.shown.screen.clone().expect("a screen");
        let slot = &screen.reveals[0];
        assert_eq!(beside_its_name(&screen, slot, app.shown.size, None), Ok(()));
        let button = screen.laid.rect(slot.button).expect("laid out");
        // A window whose lower right corner, where the note lies, is the Reveal.
        let corner = Viewport::new(button.x1 as f32 + 16.0, button.y1 as f32 + 16.0);
        let mut toasts = toast::Toasts::default();
        toasts.push(JobId::new("1"), "Download queued".to_owned());
        let colors = colors::of(app.page.mode());
        let note = toasts
            .draw(&mut app.page.fonts, corner, colors)
            .expect("drawn")
            .expect("a note");
        assert_eq!(
            beside_its_name(&screen, slot, app.shown.size, Some(&note)),
            Err(Refusal::NotInView)
        );
    }

    /// An app whose game has long names, a long title and a long unbroken source.
    fn long_app(skin: &str, mode: Mode, size: (f32, f32)) -> App {
        let mut app = fixture_app(None);
        app.page
            .choose_built_in(gogo_skins::named(skin).expect("built in"))
            .expect("loads");
        app.page.want = Some(mode);
        app.draw_window(size, 1.0);
        app.show(at(10));
        let long = "A_VERY_LONG_VARIABLE_NAME_".repeat(8);
        let title = "A Very Long Title of a Game ".repeat(8);
        change_env(&mut app, |row| {
            rename(row, "DXVK_HUD", &long, Some(&"x".repeat(200)));
            rename(row, "WINEDLLOVERRIDES", &format!("{long}TOO"), None);
        });
        let (_, slot) = app
            .data
            .backend()
            .subscriptions
            .iter()
            .find(|(key, _)| key.name() == "game")
            .cloned()
            .expect("subscribed");
        let mut game = Scope::call(&app.data.scope(), "game", &[&Value::str("1")])
            .expect("known")
            .expect("read");
        let Value::Map(fields) = &mut game else {
            panic!("no game");
        };
        fields.insert("title".to_owned(), Value::str(title));
        slot.set(game);
        app.wake();
        app.draw_window(size, 1.0);
        app.show(at(600));
        app
    }

    #[test]
    fn every_built_in_skin_reveals_in_a_narrow_window_with_long_texts() {
        let size = (640.0, 3200.0);
        for skin in gogo_skins::builtin() {
            for mode in [Mode::Dark, Mode::Light] {
                let name = skin.name;
                let mut app = long_app(name, mode, size);
                if !heard(&mut app, REVEAL) {
                    press(&mut app, "Overview", 30);
                    app.draw_window(size, 1.0);
                    app.show(at(40));
                }
                let tree = app.accessibility_tree();
                let (id, _) = tree
                    .nodes
                    .iter()
                    .find(|(_, n)| n.label() == Some(REVEAL))
                    .unwrap_or_else(|| panic!("{name} {mode:?}: no Reveal"));
                let request = ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: None,
                };
                app.accessibility_action(request, at(1_000));
                app.draw_window(size, 1.0);
                app.show(at(1_000));
                assert!(shows(&app), "{name} {mode:?}: not shown");
            }
        }
    }

    #[test]
    fn every_built_in_skin_reveals_in_both_modes() {
        for skin in gogo_skins::builtin() {
            for mode in [Mode::Dark, Mode::Light] {
                let name = skin.name;
                let mut app = fixture_app(None);
                app.page
                    .choose_built_in(gogo_skins::named(name).expect("built in"))
                    .expect("loads");
                app.page.want = Some(mode);
                // Tall enough for all of a two-column game page.
                app.draw_window((1600.0, 2400.0), 1.0);
                app.show(at(10));
                // Slab opens the page on another tab than the one with the table.
                if !heard(&mut app, REVEAL) {
                    press(&mut app, "Overview", 20);
                    app.draw_window((1600.0, 2400.0), 1.0);
                    app.show(at(30));
                }
                let tree = app.accessibility_tree();
                let (id, _) = tree
                    .nodes
                    .iter()
                    .find(|(_, n)| n.label() == Some(REVEAL))
                    .unwrap_or_else(|| panic!("{name} {mode:?}: no Reveal"));
                let request = ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: *id,
                    data: None,
                };
                app.accessibility_action(request, at(1_000));
                app.draw_window((1600.0, 2400.0), 1.0);
                app.show(at(1_000));
                assert!(shows(&app), "{name} {mode:?}: not shown");
            }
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
        assert!(told(&mut app, "The value was hidden again"));
    }
}
