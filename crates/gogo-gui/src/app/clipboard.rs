//! `clipboard.copy`, driven as the shell drives the app.

use std::collections::BTreeMap;

use gogo_gui_model::SourceKey;
use gogo_ui_shell::accesskit::Role;
use gogo_ui_shell::{CLIPBOARD_MAX, ShellApp as _};

use super::tests::{app, frame, press};
use super::*;

/// The built-in skin with a button that copies the account's name.
fn with_button() -> App {
    let mut files = gogo_skins::default().to_files();
    let (_, data) = files
        .iter_mut()
        .find(|(p, _)| p == "routes/shell.kdl")
        .expect("a file");
    let text = String::from_utf8(std::mem::take(data)).expect("utf-8");
    let row = "row style=\"account\" when=\"{account.signed_in}\" {";
    assert!(text.contains(row));
    let button = "button \"Copy name\" action=\"clipboard.copy\" args=\"{account.username}\" \
                  when=\"{account.username != null}\"";
    *data = text
        .replace(row, &format!("{button}\n            {row}"))
        .into_bytes();
    let mut app = app();
    app.page.replace_built_in(files);
    frame(&mut app);
    app
}

fn name(app: &mut App, username: &str) {
    let value = Value::Map(BTreeMap::from([
        ("signed_in".to_owned(), Value::Bool(true)),
        ("username".to_owned(), Value::str(username)),
        ("avatar".to_owned(), Value::Null),
    ]));
    let key = SourceKey::new("account", &[]).expect("a source");
    let backend = app.data.backend();
    let (_, slot) = backend
        .subscriptions
        .iter()
        .find(|(k, _)| *k == key)
        .expect("watched");
    slot.set(value);
    app.data.pump();
    frame(app);
}

fn copied(app: &mut App) -> Option<String> {
    app.copied().map(|t| t.as_str().to_owned())
}

#[test]
fn a_press_puts_the_field_on_the_clipboard_once() {
    let mut app = with_button();
    assert_eq!(copied(&mut app), None);
    press(&mut app, Role::Button, "Copy name", 10);
    assert_eq!(copied(&mut app), Some("player-one".to_owned()));
    assert_eq!(copied(&mut app), None, "taken once");
}

#[test]
fn what_is_written_is_plain_bounded_and_never_logged() {
    let mut app = with_button();
    name(&mut app, "secret-marker\n\tx\u{202e}y\u{2067}z\u{7}");
    press(&mut app, Role::Button, "Copy name", 10);
    assert_eq!(copied(&mut app), Some("secret-marker  xyz".to_owned()));
    let said = SAID.lock().expect("not poisoned").join("\n");
    assert!(!said.contains("secret-marker"), "{said}");

    name(&mut app, &"x".repeat(CLIPBOARD_MAX * 2));
    press(&mut app, Role::Button, "Copy name", 20);
    assert_eq!(copied(&mut app).map(|t| t.len()), Some(CLIPBOARD_MAX));

    // Nothing left of it: the clipboard keeps what it has.
    name(&mut app, "\u{202e}");
    press(&mut app, Role::Button, "Copy name", 30);
    assert_eq!(copied(&mut app), None);
}
