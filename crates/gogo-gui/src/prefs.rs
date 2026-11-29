//! The window's own on-or-off settings, `gui.big_screen` and `gui.reduced_motion`
//! (design 25 §9). Each is a file in the GUI's state folder, beside the chosen skin. Until
//! the user chooses, reduced motion follows the desktop.

use std::fs::File;
use std::io::{self, Read as _};
use std::path::PathBuf;

use gogo_gui_model::GuiFlag;

/// What one setting is.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Flag {
    /// What the user chose, if they did.
    choice: Option<bool>,
    /// Whether that choice is in its file.
    kept: bool,
}

/// The settings, and where they are kept.
#[derive(Debug, Default)]
pub(crate) struct Prefs {
    state: Option<PathBuf>,
    flags: [Flag; GuiFlag::ALL.len()],
    /// Big screen for this run only (`--big-screen`), until it is set.
    big_screen_once: bool,
    /// The desktop asks for reduced motion.
    desktop_reduced: bool,
}

fn index(flag: GuiFlag) -> usize {
    match flag {
        GuiFlag::BigScreen => 0,
        GuiFlag::ReducedMotion => 1,
    }
}

fn file(flag: GuiFlag) -> &'static str {
    match flag {
        GuiFlag::BigScreen => "big-screen",
        GuiFlag::ReducedMotion => "reduced-motion",
    }
}

impl Prefs {
    /// Reads what is kept in `state`. Without a folder, nothing is read or written.
    pub(crate) fn load(state: Option<PathBuf>) -> Prefs {
        let flags = GuiFlag::ALL.map(|flag| {
            let choice = state.as_ref().and_then(|dir| {
                let mut text = String::new();
                File::open(dir.join(file(flag)))
                    .and_then(|f| f.take(8).read_to_string(&mut text))
                    .ok()?;
                match text.trim() {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                }
            });
            Flag {
                choice,
                kept: choice.is_some(),
            }
        });
        Prefs {
            state,
            flags,
            big_screen_once: false,
            desktop_reduced: false,
        }
    }

    /// Says what the desktop asks of motion.
    pub(crate) fn desktop_reduces_motion(&mut self, reduced: bool) {
        self.desktop_reduced = reduced;
    }

    /// Turns big screen on for this run, without keeping it, if `once`.
    pub(crate) fn big_screen_once(mut self, once: bool) -> Prefs {
        self.big_screen_once = once;
        self
    }

    /// Whether `flag` is on: for this run only, else what the user chose, either way,
    /// else for reduced motion what the desktop asks, else off.
    pub(crate) fn on(&self, flag: GuiFlag) -> bool {
        let unchosen = flag == GuiFlag::ReducedMotion && self.desktop_reduced;
        self.once(flag) || self.flags[index(flag)].choice.unwrap_or(unchosen)
    }

    fn once(&self, flag: GuiFlag) -> bool {
        flag == GuiFlag::BigScreen && self.big_screen_once
    }

    /// Whether the value of `flag` comes from its file.
    pub(crate) fn kept(&self, flag: GuiFlag) -> bool {
        !self.once(flag) && self.flags[index(flag)].kept
    }

    /// Chooses a value, for this run at once, and keeps it. An error means it applies
    /// but was not kept.
    pub(crate) fn set(&mut self, flag: GuiFlag, on: bool) -> io::Result<()> {
        if flag == GuiFlag::BigScreen {
            self.big_screen_once = false;
        }
        let slot = &mut self.flags[index(flag)];
        if slot.choice == Some(on) && slot.kept {
            return Ok(());
        }
        *slot = Flag {
            choice: Some(on),
            kept: false,
        };
        let Some(state) = &self.state else {
            return Ok(());
        };
        crate::skins::keep(state, file(flag), if on { "on" } else { "off" })?;
        slot.kept = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_choice_is_kept_for_the_next_run() {
        let dir = tempfile::tempdir().expect("a folder");
        let state = dir.path().join("gui");
        let mut prefs = Prefs::load(Some(state.clone()));
        for flag in GuiFlag::ALL {
            assert!(!prefs.on(flag) && !prefs.kept(flag));
        }

        prefs.set(GuiFlag::BigScreen, true).expect("kept");
        prefs.set(GuiFlag::ReducedMotion, false).expect("kept");
        let again = Prefs::load(Some(state.clone()));

        assert!(again.on(GuiFlag::BigScreen) && again.kept(GuiFlag::BigScreen));
        // Off by choice is a choice.
        assert!(!again.on(GuiFlag::ReducedMotion) && again.kept(GuiFlag::ReducedMotion));
    }

    #[test]
    fn a_file_that_says_neither_is_no_choice() {
        let dir = tempfile::tempdir().expect("a folder");
        std::fs::write(dir.path().join("big-screen"), "yes please\n").expect("written");

        let prefs = Prefs::load(Some(dir.path().to_owned()));

        assert!(!prefs.on(GuiFlag::BigScreen) && !prefs.kept(GuiFlag::BigScreen));
    }

    #[test]
    fn without_a_folder_a_choice_lasts_the_run() {
        let mut prefs = Prefs::load(None);

        prefs
            .set(GuiFlag::BigScreen, true)
            .expect("nothing to write");

        assert!(prefs.on(GuiFlag::BigScreen) && !prefs.kept(GuiFlag::BigScreen));
    }

    #[test]
    fn big_screen_for_one_run_is_not_kept_and_can_be_turned_off() {
        let dir = tempfile::tempdir().expect("a folder");
        let state = dir.path().join("gui");
        let mut prefs = Prefs::load(Some(state.clone())).big_screen_once(true);
        assert!(prefs.on(GuiFlag::BigScreen) && !prefs.kept(GuiFlag::BigScreen));
        assert!(!prefs.on(GuiFlag::ReducedMotion));
        assert!(!Prefs::load(Some(state.clone())).on(GuiFlag::BigScreen));

        prefs.set(GuiFlag::BigScreen, false).expect("kept");

        assert!(!prefs.on(GuiFlag::BigScreen) && prefs.kept(GuiFlag::BigScreen));
        assert!(!Prefs::load(Some(state)).on(GuiFlag::BigScreen));
    }

    #[test]
    fn reduced_motion_follows_the_desktop_until_the_user_chooses() {
        for chosen in [false, true] {
            let mut prefs = Prefs::load(None);
            for asked in [true, false] {
                prefs.desktop_reduces_motion(asked);
                assert_eq!(prefs.on(GuiFlag::ReducedMotion), asked);
                assert!(!prefs.on(GuiFlag::BigScreen));
            }

            prefs
                .set(GuiFlag::ReducedMotion, chosen)
                .expect("nothing to write");

            for asked in [true, false] {
                prefs.desktop_reduces_motion(asked);
                assert_eq!(prefs.on(GuiFlag::ReducedMotion), chosen);
            }
        }
    }

    #[test]
    fn a_choice_that_can_not_be_written_still_applies() {
        let dir = tempfile::tempdir().expect("a folder");
        let blocked = dir.path().join("gui");
        std::fs::write(&blocked, "a file where the folder goes").expect("written");
        let mut prefs = Prefs::load(Some(blocked));

        assert!(prefs.set(GuiFlag::BigScreen, true).is_err());

        assert!(prefs.on(GuiFlag::BigScreen) && !prefs.kept(GuiFlag::BigScreen));
    }
}
