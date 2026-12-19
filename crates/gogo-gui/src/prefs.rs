//! The window's own settings besides the skin: `gui.big_screen`, `gui.reduced_motion` and
//! `gui.mode` (design 25 §9). Each is a file in the GUI's state folder, beside the chosen
//! skin. Until the user chooses, reduced motion and the mode follow the desktop.

use std::io;
use std::path::PathBuf;

use gogo_gui_model::GuiFlag;
use gogo_skin::Mode;

/// The mode's file, and what it says for following the desktop.
const MODE: &str = "mode";
pub(crate) const SYSTEM: &str = "system";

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
    /// The mode the user chose; `None` follows the desktop.
    mode: Option<Mode>,
    /// Whether the mode's file holds a choice, following the desktop included.
    mode_kept: bool,
    /// A mode for this run only (`--mode`), until one is set.
    mode_once: Option<Mode>,
    /// The mode the desktop prefers, if it says.
    desktop_mode: Option<Mode>,
}

/// The first `max` bytes of the file `name` in the GUI's state folder, `None` when
/// there is none. A folder or file that is refused or can't be read is `None` too (the
/// default applies), but it is logged: it is not the same as nothing being there.
pub(crate) fn read_setting(state: &std::path::Path, name: &str, max: usize) -> Option<Vec<u8>> {
    let dir = match gogo::state::PrivateDir::open(state, false) {
        Ok(dir) => dir?,
        Err(e) => {
            tracing::warn!(
                "the GUI's settings are not read: {}",
                crate::core::log_line(&e.to_string())
            );
            return None;
        }
    };
    match dir.read_head(name, max) {
        Ok(raw) => raw,
        Err(e) => {
            tracing::warn!(
                "the setting {name:?} is not read ({})",
                crate::core::log_line(&e.to_string())
            );
            None
        }
    }
}

/// The first few bytes of a setting's file, without the line's end.
fn read(state: &std::path::Path, name: &str) -> Option<String> {
    let raw = read_setting(state, name, 8)?;
    Some(String::from_utf8(raw).ok()?.trim().to_owned())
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
            let choice = state
                .as_ref()
                .and_then(|dir| match read(dir, file(flag))?.as_str() {
                    "on" => Some(true),
                    "off" => Some(false),
                    _ => None,
                });
            Flag {
                choice,
                kept: choice.is_some(),
            }
        });
        let kept = state
            .as_ref()
            .and_then(|dir| match read(dir, MODE)?.as_str() {
                SYSTEM => Some(None),
                word => Mode::from_name(word).map(Some),
            });
        Prefs {
            state,
            flags,
            big_screen_once: false,
            desktop_reduced: false,
            mode: kept.flatten(),
            mode_kept: kept.is_some(),
            mode_once: None,
            desktop_mode: None,
        }
    }

    /// Draws in `mode` for this run, without keeping it.
    pub(crate) fn mode_once(mut self, mode: Option<Mode>) -> Prefs {
        self.mode_once = mode;
        self
    }

    /// Says what mode the desktop prefers.
    pub(crate) fn desktop_prefers(&mut self, mode: Option<Mode>) {
        self.desktop_mode = mode;
    }

    /// The mode asked of a skin: for this run only, else what the user chose, else the
    /// desktop's. `None` leaves it to the skin.
    pub(crate) fn mode(&self) -> Option<Mode> {
        self.mode_once.or(self.mode).or(self.desktop_mode)
    }

    /// The value of `gui.mode`: `system`, `dark` or `light`.
    /// With only the desktop preferring a mode, the row reads `system` from `default`, while
    /// the mode drawn follows the desktop.
    pub(crate) fn mode_setting(&self) -> &'static str {
        self.mode_once.or(self.mode).map_or(SYSTEM, Mode::name)
    }

    /// Whether that value comes from its file.
    pub(crate) fn mode_kept(&self) -> bool {
        self.mode_once.is_none() && self.mode_kept
    }

    /// Chooses a mode, `None` to follow the desktop, for this run at once, and keeps it.
    /// An error means it applies but was not kept.
    pub(crate) fn set_mode(&mut self, mode: Option<Mode>) -> io::Result<()> {
        self.mode_once = None;
        if self.mode == mode && self.mode_kept {
            return Ok(());
        }
        (self.mode, self.mode_kept) = (mode, false);
        let Some(state) = &self.state else {
            return Ok(());
        };
        crate::skins::keep(state, MODE, mode.map_or(SYSTEM, Mode::name))?;
        self.mode_kept = true;
        Ok(())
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
        let dir = crate::skins::private_tmp();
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
        let dir = crate::skins::private_tmp();
        std::fs::write(dir.path().join("big-screen"), "yes please\n").expect("written");
        // A control: the folder is read at all (a refused one would pass this test blind).
        std::fs::write(dir.path().join("reduced-motion"), "on\n").expect("written");

        let prefs = Prefs::load(Some(dir.path().to_owned()));

        assert!(prefs.on(GuiFlag::ReducedMotion) && prefs.kept(GuiFlag::ReducedMotion));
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
        let dir = crate::skins::private_tmp();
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
    fn the_mode_is_this_run_s_else_the_choice_else_the_desktop_s_else_the_skin_s() {
        let (dark, light) = (Some(Mode::Dark), Some(Mode::Light));
        for (once, chosen, desktop, asked) in [
            (None, None, None, None),
            (None, None, dark, dark),
            (None, light, dark, light),
            (None, dark, light, dark),
            (light, dark, dark, light),
        ] {
            let mut prefs = Prefs::load(None);
            prefs.set_mode(chosen).expect("nothing to write");
            prefs = prefs.mode_once(once);
            prefs.desktop_prefers(desktop);

            assert_eq!(prefs.mode(), asked, "{once:?} {chosen:?} {desktop:?}");
        }
    }

    #[test]
    fn a_chosen_mode_is_kept_and_the_desktop_can_be_followed_again() {
        let dir = crate::skins::private_tmp();
        let state = dir.path().join("gui");
        let mut prefs = Prefs::load(Some(state.clone()));
        assert_eq!((prefs.mode_setting(), prefs.mode_kept()), (SYSTEM, false));
        for chosen in [Some(Mode::Light), Some(Mode::Dark), None] {
            prefs.set_mode(chosen).expect("kept");
            let again = Prefs::load(Some(state.clone()));

            assert_eq!((again.mode(), again.mode_kept()), (chosen, true));
            assert_eq!(again.mode_setting(), chosen.map_or(SYSTEM, Mode::name));
        }
        std::fs::write(state.join(MODE), "mauve").expect("written");
        assert!(!Prefs::load(Some(state)).mode_kept());
    }

    #[test]
    fn a_mode_for_one_run_is_not_kept_and_setting_one_ends_it() {
        let dir = crate::skins::private_tmp();
        let state = dir.path().join("gui");
        let mut prefs = Prefs::load(Some(state.clone())).mode_once(Some(Mode::Light));
        assert_eq!((prefs.mode_setting(), prefs.mode_kept()), ("light", false));
        assert_eq!(Prefs::load(Some(state.clone())).mode(), None);

        prefs.set_mode(None).expect("kept");

        assert_eq!((prefs.mode(), prefs.mode_setting()), (None, SYSTEM));
    }

    #[test]
    fn a_choice_that_can_not_be_written_still_applies() {
        let dir = crate::skins::private_tmp();
        let blocked = dir.path().join("gui");
        std::fs::write(&blocked, "a file where the folder goes").expect("written");
        let mut prefs = Prefs::load(Some(blocked));

        assert!(prefs.set(GuiFlag::BigScreen, true).is_err());

        assert!(prefs.on(GuiFlag::BigScreen) && !prefs.kept(GuiFlag::BigScreen));
    }
}
