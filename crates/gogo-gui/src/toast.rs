//! The app's own note that a job was queued (design 25 §4): bottom right, over the page,
//! with nothing to press. It is shown only while nothing else is over the page, so it
//! never hides a question and a screen reader hears it, and its time runs from when it is
//! first on the display.

use std::time::Duration;

use gogo_contract::Value;
use gogo_gui_model::{JobId, JobKind, JobStatus};
use gogo_ui_interact::{Layer, LayerId, LayerKind};
use gogo_ui_ir::{Dim, Kind, Node, Paint, Position, Role, Sides, Stroke, TextStyle, Tree};
use gogo_ui_layout::{Laid, Rect, Scroll, Viewport, layout};
use gogo_ui_scene::{DisplayList, SceneState, build};
use gogo_ui_text::FontSet;

use crate::colors::Colors;
use crate::panel::PanelError;
use crate::plain;

/// How long it stays.
pub(crate) const SHOWN_FOR: Duration = Duration::from_secs(5);

/// The most jobs named; the older ones are counted.
const LINES: usize = 3;

/// The longest game title named.
const TITLE: usize = 60;

const WIDTH: f32 = 360.0;
const MARGIN: f32 = 16.0;

const LAYER: LayerId = LayerId(0x746f_6173_7400_0001);
const BOX: &str = "toast/box";

/// What the note says about one job.
pub(crate) fn line(status: &JobStatus) -> String {
    let what = match status.kind {
        JobKind::Download => "Download",
        JobKind::Update => "Update",
        JobKind::Setup => "Setup",
        JobKind::DlcAdd => "Add DLC",
        JobKind::DlcRemove => "Remove DLC",
        JobKind::Saves => "Cloud saves",
        JobKind::RuntimeInstall => "Runtime install",
        JobKind::Move => "Move",
        JobKind::Rollback => "Rollback",
        JobKind::Verify => "Verify files",
        JobKind::Snapshot => "Snapshot",
        JobKind::Remove => "Removal",
    };
    let title = status
        .game
        .as_ref()
        .and_then(|game| match game {
            Value::Map(game) => game.get("title"),
            _ => None,
        })
        .and_then(Value::as_str)
        .map(|title| plain::name(title, TITLE))
        .filter(|title| !title.is_empty());
    match title {
        Some(title) => plain::isolate(&format!("Added to the queue: {what} \u{b7} {title}")),
        None => format!("Added to the queue: {what}"),
    }
}

/// The jobs the note names, and when it goes.
#[derive(Default)]
pub(crate) struct Toasts {
    /// The newest jobs, [`LINES`] at most.
    jobs: Vec<(JobId, String)>,
    /// How many older ones there are.
    older: usize,
    /// `None` until the note, as it is now, is on the display.
    until: Option<Duration>,
    /// Changes with what is to be shown.
    revision: u64,
}

impl Toasts {
    /// Names another job, and starts the time over.
    pub(crate) fn push(&mut self, job: JobId, line: String) {
        self.jobs.push((job, line));
        if self.jobs.len() > LINES {
            self.jobs.remove(0);
            self.older += 1;
        }
        self.until = None;
        self.revision += 1;
    }

    pub(crate) fn revision(&self) -> u64 {
        self.revision
    }

    /// The note of `revision` is on the display since `at`.
    pub(crate) fn presented(&mut self, revision: u64, at: Duration) {
        if revision == self.revision && !self.jobs.is_empty() {
            self.until.get_or_insert(at.saturating_add(SHOWN_FOR));
        }
    }

    /// A frame without the note is on the display: its time starts over when it is back.
    pub(crate) fn hidden(&mut self) {
        self.until = None;
    }

    /// Drops the note if its time is up at `at`.
    pub(crate) fn expire(&mut self, at: Duration) -> bool {
        let up = self.until.is_some_and(|until| at >= until);
        if up {
            self.jobs.clear();
            self.older = 0;
            self.until = None;
            self.revision += 1;
        }
        up
    }

    pub(crate) fn deadline(&self) -> Option<Duration> {
        self.until
    }

    /// The note for a window of `view`, if there is anything to say.
    pub(crate) fn draw(
        &self,
        fonts: &mut FontSet,
        view: Viewport,
        colors: &Colors,
    ) -> Result<Option<Drawn>, PanelError> {
        if self.jobs.is_empty() {
            return Ok(None);
        }
        let mut root = Node::new(Kind::Box);
        root.layout.width = Dim::Px(view.width);
        root.layout.height = Dim::Px(view.height);
        let mut tree = Tree::new("toast", root);

        let mut card = Node::new(Kind::Box);
        card.layout.position = Position::Absolute;
        card.layout.inset = Sides {
            top: Dim::Auto,
            right: Dim::Px(view.safe_x + MARGIN),
            bottom: Dim::Px(view.safe_y + MARGIN),
            left: Dim::Auto,
        };
        let room = view.width - 2.0 * (view.safe_x + MARGIN);
        card.layout.width = Dim::Px(WIDTH.min(room));
        card.layout.row_gap = 6.0;
        card.layout.padding = Sides {
            top: 12.0,
            right: 14.0,
            bottom: 12.0,
            left: 14.0,
        };
        card.paint = Paint::solid(colors.card);
        card.paint.radius = [8.0; 4];
        card.paint.border = [Some(Stroke {
            width: 1.0,
            color: colors.edge,
        }); 4];
        let root = tree.root();
        let card = tree.add_child(root, BOX, card)?;

        // Each job is a live line of its own, so only a new one is announced.
        let text = |line: String| {
            let style = TextStyle {
                size: 14.0,
                color: colors.text,
                wrap: true,
                max_lines: 2,
                ..TextStyle::default()
            };
            let mut node = Node::new(Kind::Text { text: line, style });
            node.a11y.role = Role::Status;
            node
        };
        if self.older > 0 {
            let mut more = text(format!("{} more added to the queue", self.older));
            // It changes with every job past the newest, which have lines of their own.
            more.a11y.role = Role::Label;
            tree.add_child(card, "toast/more", more)?;
        }
        for (job, line) in &self.jobs {
            let key = format!("toast/job/{}", job.as_str());
            tree.add_child(card, key, text(line.clone()))?;
        }
        let laid = layout(&tree, fonts, view, &Scroll::none())?;
        let area = tree.by_key(BOX).and_then(|id| laid.rect(id));
        Ok(Some(Drawn {
            tree,
            laid,
            area,
            revision: self.revision,
        }))
    }
}

/// The note, laid out.
pub(crate) struct Drawn {
    tree: Tree,
    laid: Laid,
    area: Option<Rect>,
    pub(crate) revision: u64,
}

impl Drawn {
    pub(crate) fn layer(&self) -> Layer<'_> {
        Layer::new(LAYER, LayerKind::Overlay, &self.tree, &self.laid)
    }

    /// Whether it lies over any of `rect`.
    pub(crate) fn covers(&self, rect: Rect) -> bool {
        self.area
            .is_some_and(|a| a.x0 < rect.x1 && rect.x0 < a.x1 && a.y0 < rect.y1 && rect.y0 < a.y1)
    }

    pub(crate) fn draw(&self, list: &mut DisplayList) {
        // The root paints nothing, so building adds the note's ops alone.
        list.ops
            .extend(build(&self.tree, &self.laid, &SceneState::new()).ops);
    }

    /// The tree, for tests.
    #[cfg(test)]
    pub(crate) fn tree(&self) -> &Tree {
        &self.tree
    }

    /// Where the card is, for tests.
    #[cfg(test)]
    pub(crate) fn area(&self) -> Option<Rect> {
        self.area
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use gogo_ui_interact::{Config, Frame, Interaction, PointerButton, Primary};
    use gogo_ui_ir::{A11y, ActionRef};
    use gogo_ui_shell::Input;

    use super::*;

    fn job(kind: JobKind, title: &str) -> JobStatus {
        let mut status = JobStatus::queued(kind);
        let title = ("title".into(), Value::str(title));
        status.game = Some(Value::Map(BTreeMap::from([title])));
        status
    }

    #[test]
    fn it_says_what_was_queued_and_for_which_game() {
        let status = job(JobKind::Update, "Example\n\u{202e}Game");
        assert_eq!(
            line(&status),
            "Added to the queue: Update \u{b7} Example Game"
        );
        let status = JobStatus::queued(JobKind::RuntimeInstall);
        assert_eq!(line(&status), "Added to the queue: Runtime install");
    }

    #[test]
    fn a_click_on_the_note_reaches_nothing_under_it() {
        let view = Viewport::new(640.0, 400.0);
        let mut fonts = FontSet::bundled();
        let mut toasts = Toasts::default();
        toasts.push(JobId::new("1"), "Added to the queue".to_owned());
        let drawn = toasts
            .draw(&mut fonts, view, &crate::colors::DARK)
            .expect("lays out")
            .expect("something to say");
        // A page that is one button all over.
        let mut root = Node::new(Kind::Box);
        root.layout.width = Dim::Px(view.width);
        root.layout.height = Dim::Px(view.height);
        let mut page = Tree::new("page", root);
        let mut button = Node::new(Kind::Box);
        button.layout.width = Dim::Px(view.width);
        button.layout.height = Dim::Px(view.height);
        button.a11y = A11y::control(Role::Button, "Under");
        button.action = Some(ActionRef::new(0));
        let root = page.root();
        page.add_child(root, "under", button).expect("a node");
        let laid = layout(&page, &mut fonts, view, &Scroll::none()).expect("lays out");
        let layers = [
            Layer::new(LayerId(1), LayerKind::Page, &page, &laid).identity(&[1]),
            drawn.layer(),
        ];
        let frame = Frame { layers: &layers };
        let mut interaction = Interaction::new(Config::new(Primary::Ctrl));
        interaction.sync(&frame);
        let mut click = |x: f64, y: f64| {
            let button = PointerButton::Primary;
            let events = [
                Input::PointerMoved { x, y },
                Input::PointerDown { button, x, y },
                Input::PointerUp { button, x, y },
            ];
            let at = Duration::from_secs(1);
            events
                .into_iter()
                .map(|e| interaction.handle(e, at, &frame).intents.len())
                .sum::<usize>()
        };
        let area = drawn.area().expect("a card");
        assert_eq!(click(area.x0 + 5.0, area.y0 + 5.0), 0);
        assert_eq!(click(20.0, 20.0), 1, "beside the note it is pressed");
    }

    #[test]
    fn many_long_lines_fit_a_small_window_and_offer_nothing_to_press() {
        let mut toasts = Toasts::default();
        let mut fonts = FontSet::bundled();
        let long = "A Very Long Game Title ".repeat(8);
        for i in 0..9 {
            let id = JobId::new(i.to_string());
            toasts.push(id, line(&job(JobKind::Download, &long)));
        }
        for view in [
            Viewport::new(640.0, 400.0),
            Viewport::new(640.0, 400.0).with_safe_area(32.0, 20.0),
        ] {
            let drawn = toasts
                .draw(&mut fonts, view, &crate::colors::DARK)
                .expect("lays out")
                .expect("something to say");
            let area = drawn.area().expect("a card");
            assert!(area.x0 >= f64::from(view.safe_x), "{area:?}");
            assert!(area.y0 >= f64::from(view.safe_y), "{area:?}");
            assert!(area.x1 <= f64::from(view.width - view.safe_x), "{area:?}");
            assert!(area.y1 <= f64::from(view.height - view.safe_y), "{area:?}");
            let tree = drawn.tree();
            assert!(tree.by_key("toast/more").is_some());
            assert!(tree.iter().all(|id| {
                let node = tree.get(id).expect("a node");
                node.action.is_none() && !node.a11y.focusable
            }));
        }
    }
}
