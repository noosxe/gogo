//! The Tab order.

use std::sync::Arc;

use crate::frame::{Frame, LayerId, Target};

/// Every focusable control in Tab order: document order within a layer (S13), layers
/// from the bottom up, and only the layers that take input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FocusOrder {
    targets: Vec<Target>,
    /// The skin's `id=` of each, beside it.
    names: Vec<Option<Arc<str>>>,
}

impl FocusOrder {
    /// The order of a frame.
    pub fn of(frame: &Frame<'_>) -> FocusOrder {
        let (targets, names) = frame
            .interactive()
            .iter()
            .flat_map(|layer| {
                layer
                    .tree
                    .focus_order()
                    .into_iter()
                    .filter_map(move |node| {
                        let name = layer.tree.get(node).and_then(|n| n.name.clone());
                        Some((layer.target(node)?, name))
                    })
            })
            .unzip();
        FocusOrder { targets, names }
    }

    /// Where the control `old` of this order went in `new`, when its key is gone but
    /// its screen draws it elsewhere, as another layout of a skin does: the control with
    /// the same `id=`, if the id names exactly one in each.
    pub(crate) fn moved<'a>(&self, old: &Target, new: &'a FocusOrder) -> Option<&'a Target> {
        let name = self.names.get(self.position(old)?)?.as_deref()?;
        self.only(old.layer, name)?;
        new.only(old.layer, name)
    }

    fn only(&self, layer: LayerId, name: &str) -> Option<&Target> {
        let mut found = self
            .targets
            .iter()
            .zip(&self.names)
            .filter(|(t, n)| t.layer == layer && n.as_deref() == Some(name))
            .map(|(t, _)| t);
        found.next().filter(|_| found.next().is_none())
    }

    /// The controls in order.
    pub fn targets(&self) -> &[Target] {
        &self.targets
    }

    pub(crate) fn position(&self, target: &Target) -> Option<usize> {
        self.targets.iter().position(|t| t.same(target))
    }

    /// The control after `from` (or before it), wrapping; the first (or last) when
    /// `from` is not in the order.
    pub(crate) fn step(&self, from: Option<&Target>, back: bool) -> Option<&Target> {
        let n = self.targets.len();
        if n == 0 {
            return None;
        }
        let next = match from.and_then(|t| self.position(t)) {
            Some(i) if back => (i + n - 1) % n,
            Some(i) => (i + 1) % n,
            None if back => n - 1,
            None => 0,
        };
        self.targets.get(next)
    }
}
