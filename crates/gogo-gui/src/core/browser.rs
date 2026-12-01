//! Opening the user's browser on one of the app's own pages (design 02 §2), and their
//! file manager on a folder the app found, behind a trait so that tests open nothing.

use std::ffi::OsStr;
use std::path::Path;
use std::process::{Command, Stdio};

pub(crate) trait Browser: Send + Sync {
    /// Opens `url`, which the app built itself. Returns at once; `false` when nothing
    /// could be started.
    fn open(&self, url: &str) -> bool;

    /// Opens the folder `dir`, which the app found itself. As [`Browser::open`].
    fn open_dir(&self, dir: &Path) -> bool;
}

pub(crate) struct SystemBrowser;

impl Browser for SystemBrowser {
    fn open(&self, url: &str) -> bool {
        start(url.as_ref())
    }

    fn open_dir(&self, dir: &Path) -> bool {
        // Only an absolute path: nothing else can be taken for an option.
        dir.is_absolute() && start(dir.as_os_str())
    }
}

fn start(what: &OsStr) -> bool {
    let program = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let started = Command::new(program)
        .arg(what)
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
