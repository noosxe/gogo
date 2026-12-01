//! Opening the user's browser on one of the app's own pages (design 02 §2), and their
//! file manager on a folder the app found, behind a trait so that tests open nothing.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

/// The app's own pages (`app.open_url`). A skin names one by kind, never by address.
pub(crate) const DOCS: &str = "https://github.com/noosxe/gogo#readme";
pub(crate) const SUPPORT: &str = "https://github.com/noosxe/gogo/issues";

/// A game's page in the GOG store, from the slug the account or the catalogue gave.
/// `None` unless the slug is a plain word: nothing else goes into an address.
pub(crate) fn store_page(slug: &str) -> Option<String> {
    let plain = |c: char| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-';
    (!slug.is_empty() && slug.chars().all(plain))
        .then(|| format!("https://www.gog.com/en/game/{slug}"))
}

pub(crate) trait Browser: Send + Sync {
    /// Opens `url`, which the app built itself. Returns at once; `false` when nothing
    /// could be started.
    fn open(&self, url: &str) -> bool;

    /// Opens the folder `dir`, which the app found itself. As [`Browser::open`].
    fn open_dir(&self, dir: &Path) -> bool;

    /// Opens the text file `file`, the app's own. As [`Browser::open`].
    fn open_file(&self, file: &Path) -> bool;
}

pub(crate) struct SystemBrowser;

impl Browser for SystemBrowser {
    fn open(&self, url: &str) -> bool {
        start(&[url.as_ref()])
    }

    fn open_dir(&self, dir: &Path) -> bool {
        // Only an absolute path: nothing else can be taken for an option.
        dir.is_absolute() && start(&[dir.as_os_str()])
    }

    fn open_file(&self, file: &Path) -> bool {
        // A text editor on macOS, whatever the file's type is bound to elsewhere.
        let text: &[&OsStr] = if cfg!(target_os = "macos") {
            &["-t".as_ref()]
        } else {
            &[]
        };
        file.is_absolute() && start(&[text, &[file.as_os_str()]].concat())
    }
}

fn start(args: &[&OsStr]) -> bool {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let started = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    match started {
        Ok(mut child) => {
            // Reaped when it ends, however long that takes.
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::store_page;

    #[test]
    fn only_a_plain_slug_makes_an_address() {
        assert_eq!(
            store_page("made_up-quest_2").as_deref(),
            Some("https://www.gog.com/en/game/made_up-quest_2")
        );
        for slug in [
            "",
            "../x",
            "a/b",
            "a?b",
            "a#b",
            "a%2e",
            "Ab",
            "a b",
            "a@evil.example",
        ] {
            assert_eq!(store_page(slug), None, "{slug}");
        }
    }
}
