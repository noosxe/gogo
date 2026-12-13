//! The inline plan cards (design 25 §4): a skin's `plan-card` in a slot of the page.
//!
//! The model plans the preview, keeps it and decides whether a press confirms it, exactly
//! as for the modal card. This module only does what the display knows: which previews the
//! page asks for, which of them are on the display with all of the card in sight, and
//! which press went to Confirm or Cancel.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::time::Duration;

use gogo_gui_model::{Outcome, Ticket};
use gogo_skin::{Input, PlanSlot, PlanView};
use gogo_ui_interact::Target;
use gogo_ui_ir::NodeId;
use gogo_ui_layout::{Rect, Viewport};

use super::answer::{Geometry, press};
use super::reveal::plainly_shown;
use super::*;
use crate::act;
use crate::data::Data;
use crate::page::{DrawError, Page, Screen};

/// An inline card that is on the display with all of it in sight.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct Seen {
    ticket: Ticket,
    /// Where its Confirm is, so a card that moved is a new one to the model.
    confirm: Rect,
    geometry: Geometry,
}

/// What the inline cards remember between frames.
#[derive(Default)]
pub(super) struct Cards {
    /// The cards on the display with all of them in sight.
    seen: Vec<Seen>,
    /// Cards whose plan came to differ from the one the user was looking at, until the
    /// user presses one of their controls.
    changed: HashSet<String>,
}

impl Cards {
    /// How many cards are on the display with all of them in sight.
    #[cfg(test)]
    pub(super) fn seen_count(&self) -> usize {
        self.seen.len()
    }
}

/// The previews the cards of `screen` ask for, and what they have ready.
fn previews(
    data: &mut Data,
    screen: &Screen,
    cards: &mut Cards,
    before: &HashMap<String, Ticket>,
) -> (HashMap<String, PlanView>, HashMap<String, Ticket>) {
    let mut views = HashMap::new();
    let mut tickets = HashMap::new();
    for slot in &screen.plans {
        let Some(call) = slot.action.and_then(|a| screen.actions.get(a)) else {
            continue;
        };
        let input = Input {
            on: None,
            value: None,
        };
        let Ok(invocation) = act::invocation(call, &data.scope(), &input) else {
            continue;
        };
        let Some((ticket, view)) = data.preview(&invocation) else {
            continue;
        };
        // Another plan under a card the user was looking at: it says so.
        let seen = |t: Ticket| cards.seen.iter().any(|s| s.ticket == t);
        if let Some(&old) = before.get(&slot.key)
            && old != ticket
            && seen(old)
        {
            cards.changed.insert(slot.key.clone());
        }
        tickets.insert(slot.key.clone(), ticket);
        if let Some(mut view) = view {
            let mut hasher = DefaultHasher::new();
            ticket.hash(&mut hasher);
            view.serial = hasher.finish();
            view.changed = cards.changed.contains(&slot.key);
            views.insert(slot.key.clone(), view);
        }
    }
    // A card that is gone has nothing to say.
    cards.changed.retain(|k| tickets.contains_key(k));
    (views, tickets)
}

/// The page bound for `view`, again with the plans its cards have ready when they are not
/// the ones it was bound with. Binding is where the previews are found, so a plan that is
/// ready already shows in the frame that asks for it.
pub(super) fn screen_with_plans(
    page: &mut Page,
    data: &mut Data,
    tickets: &mut HashMap<String, Ticket>,
    cards: &mut Cards,
    route: &str,
    view: Viewport,
    input: Option<&gogo_ui_interact::Interaction>,
) -> Result<Screen, DrawError> {
    let mut screen = page.screen(data, route, view, input)?;
    for _ in 0..2 {
        let (views, asked) = previews(data, &screen, cards, tickets);
        *tickets = asked;
        if views == page.plans {
            break;
        }
        page.plans = views;
        screen = page.screen(data, route, view, input)?;
    }
    Ok(screen)
}

/// Whether all of the card under `slot` can be read and used on the display, in a window of
/// `size`: every node plainly shown, as it is and with the focus on it, no text cut off or
/// spilling out of its box, and nothing over any of it: neither of the page nor the note
/// of a queued job, a layer of its own.
fn whole_card_shown(
    screen: &Screen,
    slot: &PlanSlot,
    size: (f32, f32),
    toast: Option<&toast::Drawn>,
) -> bool {
    all_shown(screen, slot.node, size, toast)
}

/// Whether all under `root` can be read and used on the display, as for a card
/// ([`whole_card_shown`]).
pub(super) fn all_shown(
    screen: &Screen,
    root: NodeId,
    size: (f32, f32),
    toast: Option<&toast::Drawn>,
) -> bool {
    let over = Overdraw::of(screen);
    let mut nodes = vec![root];
    while let Some(node) = nodes.pop() {
        nodes.extend_from_slice(screen.tree.children(node));
        // Node by node: a part may reach outside the slot.
        let noted = toast.is_some_and(|toast| {
            let placed = screen.laid.get(node);
            placed.is_some_and(|placed| toast.covers(placed.visible))
        });
        if noted
            || !plainly_shown(screen, node, size)
            || !readable(screen, node)
            || !uncovered(screen, node, &over)
        {
            return false;
        }
    }
    true
}

/// A node whose text is whole, and fits its box.
fn readable(screen: &Screen, node: NodeId) -> bool {
    let cut = screen.laid.text(node).is_some_and(|t| t.is_truncated());
    !cut && text_fits(screen, node)
}

/// Whether the text of `node`, cut or whole, stays inside its box; true of a node with
/// none.
pub(super) fn text_fits(screen: &Screen, node: NodeId) -> bool {
    let (Some(text), Some(placed)) = (screen.laid.text(node), screen.laid.get(node)) else {
        return true;
    };
    let (w, h) = text.size();
    let content = placed.content;
    f64::from(w) <= content.x1 - content.x0 + 0.5 && f64::from(h) <= content.y1 - content.y0 + 0.5
}

/// What the lifted widgets of a page draw (design 28 §1): drawn after the whole page in
/// document order, one can lie over another with what it draws outside its boxes.
pub(super) struct Overdraw {
    /// The lifted root each node is under, by node index.
    roots: Vec<Option<NodeId>>,
    /// Each node under a lifted root, in the order drawn, with its root and where its
    /// paint can reach.
    paint: Vec<(NodeId, Rect)>,
}

impl Overdraw {
    pub(super) fn of(screen: &Screen) -> Overdraw {
        let order = screen.laid.order();
        let mut roots = vec![None; order.iter().map(|id| id.index() + 1).max().unwrap_or(0)];
        let mut paint = Vec::new();
        for &id in order {
            let Some(node) = screen.tree.get(id) else {
                continue;
            };
            let own = matches!(node.drawn_by, gogo_ui_ir::DrawnBy::App(p) if p.lifted);
            let above = screen.tree.parent(id).and_then(|p| roots[p.index()]);
            let root = if own { Some(id) } else { above };
            roots[id.index()] = root;
            if let (Some(root), Some(placed)) = (root, screen.laid.get(id)) {
                // Its focus look too, which is drawn while it has the focus.
                let focus = node.focus_paint.as_ref().map_or(0.0, gogo_ui_scene::reach);
                let reach = gogo_ui_scene::reach(&node.paint).max(focus);
                let r = placed.rect;
                let at = Rect::new(r.x0 - reach, r.y0 - reach, r.x1 + reach, r.y1 + reach);
                paint.push((root, at));
            }
        }
        Overdraw { roots, paint }
    }

    /// Whether a lifted widget drawn after the one `node` is in reaches over `r`.
    fn covers(&self, node: NodeId, r: Rect) -> bool {
        let Some(mine) = self.roots.get(node.index()).copied().flatten() else {
            return false;
        };
        let Some(last) = self.paint.iter().rposition(|(root, _)| *root == mine) else {
            return false;
        };
        self.paint[last + 1..]
            .iter()
            .any(|(_, at)| at.x0 < r.x1 && at.x1 > r.x0 && at.y0 < r.y1 && at.y1 > r.y0)
    }
}

/// Whether the topmost thing at the centre and at the four corners of `node`, a little in,
/// is the node or one under it, and no lifted widget drawn after it reaches over it.
pub(super) fn uncovered(screen: &Screen, node: NodeId, over: &Overdraw) -> bool {
    let Some(placed) = screen.laid.get(node) else {
        return false;
    };
    if over.covers(node, placed.visible) {
        return false;
    }
    let r = placed.visible;
    let (w, h) = (r.x1 - r.x0, r.y1 - r.y0);
    if w <= 0.0 || h <= 0.0 {
        return true;
    }
    let inset = 2.0_f64.min(w / 2.0).min(h / 2.0);
    let points = [
        ((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0),
        (r.x0 + inset, r.y0 + inset),
        (r.x1 - inset, r.y0 + inset),
        (r.x0 + inset, r.y1 - inset),
        (r.x1 - inset, r.y1 - inset),
    ];
    points.iter().all(|&(x, y)| {
        let mut at = screen.laid.hit(x, y);
        while let Some(id) = at {
            if id == node {
                return true;
            }
            at = screen.tree.parent(id);
        }
        false
    })
}

impl App {
    /// The frame just taken over is on the display since `at`: the cards that show all of
    /// themselves are presented, and those that moved, went or are covered are not.
    pub(super) fn inline_presented(&mut self, at: Duration) {
        let covered = self.data.modal_ticket().is_some()
            || self.shown.dialog.is_some()
            || self.shown.panel.is_some()
            || self.shown.popup.is_some()
            || self.popups.top().is_some();
        let mut now = Vec::new();
        if let (false, Some(screen)) = (covered, &self.shown.screen) {
            let geometry = Geometry {
                scale: self.shown.scale,
                size: self.shown.size,
                safe: self.shown.safe,
                mode: self.shown.mode,
            };
            for slot in &screen.plans {
                let (Some(confirm), Some(&ticket)) =
                    (slot.confirm, self.shown.plan_tickets.get(&slot.key))
                else {
                    continue;
                };
                let toast = self.shown.toast.as_deref();
                if !whole_card_shown(screen, slot, self.shown.size, toast) {
                    continue;
                }
                if let Some(placed) = screen.laid.get(confirm) {
                    now.push(Seen {
                        ticket,
                        confirm: placed.rect,
                        geometry,
                    });
                }
            }
        }
        let before = std::mem::replace(&mut self.inline.seen, now.clone());
        for old in before.iter().filter(|s| !now.contains(s)) {
            self.data.disarm(old.ticket);
        }
        for new in now.iter().filter(|s| !before.contains(s)) {
            let latest = self.interaction.latest();
            self.data.presented(new.ticket, act::number(latest), at);
        }
    }

    /// Whether `node` is Confirm or Cancel of a card of the page `target` is on.
    pub(super) fn is_inline_control(&self, target: &Target) -> bool {
        self.shown.screen.as_ref().is_some_and(|screen| {
            screen.layer().id == target.layer
                && screen
                    .plans
                    .iter()
                    .any(|p| [p.confirm, p.cancel].contains(&Some(target.node)))
        })
    }

    /// A press on Confirm or Cancel of an inline card.
    pub(super) fn press_inline(
        &mut self,
        node: NodeId,
        provenance: &gogo_ui_interact::InputProvenance,
    ) {
        let Some(screen) = self.shown.screen.clone() else {
            return;
        };
        let Some(slot) = screen
            .plans
            .iter()
            .find(|p| [p.confirm, p.cancel].contains(&Some(node)))
        else {
            return;
        };
        let Some(&ticket) = self.shown.plan_tickets.get(&slot.key) else {
            return;
        };
        // The user has answered what they saw.
        self.inline.changed.remove(&slot.key);
        if slot.confirm == Some(node) {
            // The model decides: it was presented, the press is fresh, it is not a
            // repeat, nothing is over it and the dwell is over.
            if self.data.confirm(ticket, press(provenance)) != Outcome::Ignored {
                self.effects();
            }
        } else {
            self.data.cancel(ticket);
        }
    }
}
