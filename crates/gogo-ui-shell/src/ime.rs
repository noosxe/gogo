//! The input method through winit: its events as input, and telling it whether text is
//! wanted and where.

use gogo_ui_interact::{ImeInput, Input};
use winit::dpi::{PhysicalPosition, PhysicalSize};
use winit::event::Ime;
use winit::window::Window;

/// Where text is being typed, in the logical px of the frame: the input method puts its candidates
/// beside it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImeArea {
    /// From the left edge of the window.
    pub x: f64,
    /// From its top.
    pub y: f64,
    /// The width.
    pub width: f64,
    /// The height.
    pub height: f64,
}

impl ImeArea {
    /// The same place in device px, at `scale` device px per logical px.
    fn at_scale(self, scale: f64) -> ImeArea {
        ImeArea {
            x: self.x * scale,
            y: self.y * scale,
            width: self.width * scale,
            height: self.height * scale,
        }
    }
}

pub(crate) fn input(event: &Ime) -> Option<Input> {
    Some(Input::Ime(match event {
        Ime::Enabled => return None,
        Ime::Preedit(text, cursor) => ImeInput::Preedit {
            text: text.clone(),
            cursor: *cursor,
        },
        Ime::Commit(text) => ImeInput::Commit(text.clone()),
        Ime::Disabled => ImeInput::Disabled,
    }))
}

/// What the window was last told, in device px.
#[derive(Debug, Default)]
pub(crate) struct Wanted(Option<ImeArea>);

impl Wanted {
    /// What changes when the application now wants `area`: whether text is allowed,
    /// and where it goes.
    fn change(&mut self, area: Option<ImeArea>) -> (Option<bool>, Option<ImeArea>) {
        if area == self.0 {
            return (None, None);
        }
        let allowed = (area.is_some() != self.0.is_some()).then_some(area.is_some());
        self.0 = area;
        (allowed, area)
    }

    /// An input method is off until a field has focus, so nothing else is composed.
    pub(crate) fn tell(&mut self, window: &Window, area: Option<ImeArea>, scale: f64) {
        let (allowed, area) = self.change(area.map(|a| a.at_scale(scale)));
        if let Some(allowed) = allowed {
            window.set_ime_allowed(allowed);
        }
        if let Some(a) = area {
            window.set_ime_cursor_area(
                PhysicalPosition::new(a.x, a.y),
                PhysicalSize::new(a.width, a.height),
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_become_input() {
        assert_eq!(input(&Ime::Enabled), None);
        assert_eq!(
            input(&Ime::Preedit("ni".into(), Some((2, 2)))),
            Some(Input::Ime(ImeInput::Preedit {
                text: "ni".into(),
                cursor: Some((2, 2))
            }))
        );
        assert_eq!(
            input(&Ime::Commit("x".into())),
            Some(Input::Ime(ImeInput::Commit("x".into())))
        );
        assert_eq!(input(&Ime::Disabled), Some(Input::Ime(ImeInput::Disabled)));
    }

    #[test]
    fn the_area_is_told_in_device_px() {
        let area = ImeArea {
            x: 1.0,
            y: 2.0,
            width: 3.0,
            height: 4.0,
        };
        let doubled = ImeArea {
            x: 2.0,
            y: 4.0,
            width: 6.0,
            height: 8.0,
        };
        assert_eq!(area.at_scale(2.0), doubled);
    }

    #[test]
    fn the_window_is_told_only_what_changed() {
        let at = |x| ImeArea {
            x,
            y: 1.0,
            width: 2.0,
            height: 3.0,
        };
        let mut wanted = Wanted::default();
        assert_eq!(wanted.change(None), (None, None));
        assert_eq!(wanted.change(Some(at(1.0))), (Some(true), Some(at(1.0))));
        assert_eq!(wanted.change(Some(at(1.0))), (None, None));
        assert_eq!(wanted.change(Some(at(5.0))), (None, Some(at(5.0))));
        assert_eq!(wanted.change(None), (Some(false), None));
    }
}
