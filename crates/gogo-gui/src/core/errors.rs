//! One door for failures: every [`ErrorView`] the engine raises is made here (design 25
//! §6). The core's errors are redacted when built (design 07 §4); this scrubs them again,
//! hides the home folder and drops the CLI's own advice.

use std::fmt::Display;

use gogo::gog::error::{ApiError, AuthError};
use gogo::macapp::MacAppError;
use gogo_gui_model::ErrorView;

/// What a failure is, for the class word and exit code (design 07 §2).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Auth,
    Network,
    Other,
}

pub(crate) trait Classed: Display {
    fn class(&self) -> Class;
}

impl Classed for AuthError {
    fn class(&self) -> Class {
        match self {
            AuthError::Http(_) => Class::Network,
            _ => Class::Auth,
        }
    }
}

impl Classed for ApiError {
    fn class(&self) -> Class {
        match self {
            ApiError::Unauthorized => Class::Auth,
            ApiError::Http(_) | ApiError::RateLimited { .. } | ApiError::Status { .. } => {
                Class::Network
            }
            _ => Class::Other,
        }
    }
}

impl Classed for gogo::gog::depot::DepotError {
    fn class(&self) -> Class {
        Class::Other
    }
}

impl Classed for super::local::Unreadable {
    fn class(&self) -> Class {
        Class::Other
    }
}

impl Classed for super::local::UnreadRecords {
    fn class(&self) -> Class {
        Class::Other
    }
}

/// A folder as the app shows it (design 26 §3.7).
pub(crate) fn path(path: &str) -> String {
    crate::plain::isolate(&clean(path))
}

/// Nobody is signed in.
pub(crate) fn signed_out() -> ErrorView {
    ErrorView::new(
        "Auth",
        "Not signed in",
        "Sign in to download.",
        "Sign in again.",
        "3",
    )
}

/// The error of a download that ended with `exit_class` (design 07 §2), in the app's
/// own phrases; `file` is the first that failed.
pub(crate) fn download(exit_class: u8, file: Option<&str>) -> ErrorView {
    let (class, exit, message, hint) = match exit_class {
        3 => (
            "Auth",
            "3",
            "The sign-in was refused.",
            "Sign in again, then retry.",
        ),
        4 => (
            "Network",
            "4",
            "The server could not be reached or stopped answering.",
            "Check the connection, then retry.",
        ),
        5 => (
            "CORRUPT",
            "5",
            "The downloaded data did not match its checksum.",
            "Retry to download the damaged parts again.",
        ),
        6 => (
            "Disk",
            "6",
            "There is not enough free space.",
            "Free some space, then retry.",
        ),
        _ => (
            "Error",
            "1",
            "A file could not be written or downloaded.",
            "Retry.",
        ),
    };
    let message = match file {
        Some(file) => format!("{file}: {message}"),
        None => message.to_string(),
    };
    ErrorView::new(class, "Download failed", clean(&message), hint, exit)
}

/// A check of downloaded files that found `damaged` of them wrong.
pub(crate) fn corrupt(damaged: usize) -> ErrorView {
    let files = if damaged == 1 {
        "file does not match its checksum."
    } else {
        "files do not match their checksums."
    };
    ErrorView::new(
        "CORRUPT",
        "Verification failed",
        format!("{damaged} {files}"),
        "Repair downloads only the damaged files.",
        "5",
    )
}

/// Another run of gogo holds a file of this download.
pub(crate) fn locked() -> ErrorView {
    ErrorView::new(
        "Error",
        "Download failed",
        "Another gogo is downloading these files.",
        "Retry when it has finished.",
        "1",
    )
}

/// The home folder, with no slash at its end; `None` if there is none to hide.
pub(super) fn home() -> Option<String> {
    let home = std::env::var_os("HOME")?.into_string().ok()?;
    let home = home.trim_end_matches('/');
    (!home.is_empty()).then(|| home.to_string())
}

/// `text` with `home` written `~` wherever it is the whole leading part of a path: not
/// where another name only begins or ends with it.
pub(super) fn shorten(text: &str, home: &str) -> String {
    let in_name = |c: char| c.is_alphanumeric() || matches!(c, '_' | '-' | '.');
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, found) in text.match_indices(home) {
        let before = text[..at].chars().next_back();
        let mut after = text[at + found.len()..].chars();
        // A full stop ends a sentence unless more of a name follows it.
        let ends = match after.next() {
            None => true,
            Some('.') => !after.next().is_some_and(in_name),
            Some(c) => !in_name(c),
        };
        if ends && !before.is_some_and(in_name) {
            out.push_str(&text[copied..at]);
            out.push('~');
            copied = at + found.len();
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// `text` as one line of a log: [`clean`] with no new line, so a hostile file name or
/// message can't forge a line of its own.
pub(crate) fn log_line(text: &str) -> String {
    clean(text).replace('\n', " ")
}

/// A core error as the log may have it: plain text, with no isolates (those are for
/// what is drawn). One about a settings file quotes the line it can't read, which may hold
/// a secret: only its kind and file are kept.
pub(super) fn logged(error: &MacAppError) -> String {
    match error {
        MacAppError::Compat { path: file, .. } => format!(
            "a settings file can't be read or written: {}",
            log_line(&file.display().to_string())
        ),
        other => log_line(&other.to_string()),
    }
}

/// A doctor run that could not check `games` games. The causes are left out: they name
/// folders.
pub(crate) fn unchecked(games: u32) -> ErrorView {
    ErrorView::new(
        "Error",
        "The doctor could not check every game",
        format!("Games it could not check: {games}."),
        "Retry.",
        "1",
    )
}

/// `text` safe to show.
pub(super) fn clean(text: &str) -> String {
    // Made plain first: see [`super::text::shown`].
    let mut out = gogo::redact::scrub_text(&crate::plain::block(text));
    if let Some(home) = home() {
        out = shorten(&out, &home);
    }
    out.replace(" — run `gogo login`", "")
        .replace("run `gogo login`", "sign in")
}

/// The error screen for `error`, under the app's own `title`.
pub(crate) fn view<E: Classed>(title: &str, error: &E) -> ErrorView {
    of_class(error.class(), title, clean(&error.to_string()))
}

/// The error screen for a failure of `class`, under the app's own `title`; `message` is
/// already scrubbed.
pub(crate) fn of_class(class: Class, title: &str, message: String) -> ErrorView {
    let (class, exit, hint) = match class {
        Class::Auth => ("Auth", "3", "Sign in again."),
        Class::Network => ("Network", "4", "Check the connection and try again."),
        Class::Other => ("Error", "1", ""),
    };
    ErrorView::new(class, title, crate::plain::isolate(&message), hint, exit)
}

/// For an action the app does not carry out yet.
pub(crate) fn unavailable() -> ErrorView {
    ErrorView::usage(
        "Not available yet",
        "This version of the app can't do that.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_broken_settings_file_is_logged_without_its_text() {
        let error = MacAppError::Compat {
            path: "/made/up/10.toml".into(),
            reason: "TOML parse error: MY_TOKEN = \"CANARY".into(),
        };
        let said = logged(&error);
        assert!(
            !said.contains("CANARY") && said.contains("10.toml"),
            "{said}"
        );
    }

    /// A real reqwest error, whose own text carries the whole address.
    #[tokio::test]
    async fn a_connect_errors_address_never_reaches_the_view() {
        // Port 1 on this machine: nothing listens there.
        let address = "http://FAKE-USER:FAKE-PASS@127.0.0.1:1/token=FAKE-PATH/x?access_token=FAKE-QUERY&code=FAKE-CODE#FAKE-FRAGMENT";
        let raw = reqwest::Client::new()
            .get(address)
            .send()
            .await
            .expect_err("nothing listens");
        assert!(raw.to_string().contains("FAKE-"), "{raw}");
        let v = view("The library could not be read", &ApiError::from(raw));
        assert_eq!(v.class, "Network", "{v:?}");
        assert!(!format!("{v:?}").contains("FAKE-"), "{v:?}");
    }

    #[test]
    fn only_the_home_folder_itself_is_shortened() {
        let home = "/home/al";
        for (text, want) in [
            ("/home/al", "~"),
            ("/home/al/games", "~/games"),
            (
                "could not read /home/al/x: denied",
                "could not read ~/x: denied",
            ),
            ("nothing in /home/al.", "nothing in ~."),
            ("\"/home/al\" and path:/home/al/y", "\"~\" and path:~/y"),
            ("/home/alice/x", "/home/alice/x"),
            ("/home/al.old/x", "/home/al.old/x"),
            ("/home/al-2", "/home/al-2"),
            ("/mnt/disk/home/al/x", "/mnt/disk/home/al/x"),
        ] {
            assert_eq!(shorten(text, home), want, "{text}");
        }
    }

    #[test]
    fn views_lose_secrets_and_cli_advice() {
        let e = ApiError::Other(
            "GET https://api.gog.com/products/1?access_token=FAKE-ACCESS-91c with code \
             FAKE-Code_0123456789abcdefXYZ"
                .into(),
        );
        let v = view("The library could not be read", &e);
        assert!(!format!("{v:?}").contains("FAKE-"), "{v:?}");
        let v = view("Not signed in", &AuthError::Unauthorized);
        assert_eq!(v.message, "unauthorized");
        assert_eq!((v.class.as_str(), &*v.exit_class), ("Auth", "3"));
    }
}
