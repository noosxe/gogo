//! A skin's drawn text puts each value joined into it through the host's isolator; the
//! values the skin computes with, and a text that is one value, are left as they are.
//! One test, because the hooks are set once for the process.

use gogo_gui_testkit::FixtureScope;
use gogo_skin::expr::{Scope, TextHooks, set_text_hooks};
use gogo_skin::ir::Kind;
use gogo_skin::{Binding, DefaultSkin, Mode, SkinPackage, UiState};

fn wrap(text: &str) -> String {
    format!("\u{27e6}{text}\u{27e7}")
}

fn bound(pkg: &SkinPackage, scope: &dyn Scope) -> gogo_skin::ir::Tree {
    let ui = UiState::defaults(&pkg.manifest);
    let b = Binding {
        scope,
        ui: &ui,
        mode: Mode::Dark,
        default: Some(DefaultSkin { skin: pkg, ui: &ui }),
    };
    pkg.bind("game", &b).expect("binds").tree
}

fn texts(pkg: &SkinPackage, scope: &dyn Scope) -> Vec<String> {
    let tree = bound(pkg, scope);
    tree.iter()
        .filter_map(|id| tree.get(id))
        .filter_map(|n| match &n.kind {
            Kind::Text { text, .. } => Some(text.to_string()),
            _ => None,
        })
        .collect()
}

#[test]
fn only_a_value_joined_into_drawn_text_is_isolated() {
    set_text_hooks(TextHooks {
        isolate: wrap,
        is_mark: |c| c == '\u{301}',
        is_prefix: |c| c == '\u{600}',
    });
    let route = "route \"game\" {\n    \
        text \"Open {$id} now\"\n    \
        text \"{$id}\"\n    \
        text \"{$id == '12345678' ? 'same' : 'differs'}\"\n    \
        text \"{$id == '12345678' ? 'x' : 'y'}!\"\n    \
        text \"{$id | trim 4}!\"\n    \
        text \"{$id | trim 5}?\"\n    \
        button \"Open {$id}\"\n    \
        chip \"Id {$id}\"\n    \
        display \"Now {$id}\"\n}\n";
    let files: Vec<(String, Vec<u8>)> = gogo_skins::default()
        .to_files()
        .into_iter()
        .map(|(path, data)| match path.as_str() {
            "routes/game.kdl" => (path, route.as_bytes().to_vec()),
            _ => (path, data),
        })
        .collect();
    let pkg = SkinPackage::from_files("default", files).unwrap_or_else(|r| panic!("{r}"));
    let scope = FixtureScope::new().on("game", Some("12345678"));
    let drawn = texts(&pkg, &scope);
    for want in [
        // Joined: wrapped.
        "Open \u{27e6}12345678\u{27e7} now",
        // A lone value, and what a comparison gave: as they are.
        "12345678",
        "same",
        "\u{27e6}x\u{27e7}!",
        "\u{27e6}123\u{2026}\u{27e7}!",
        "\u{27e6}1234\u{2026}\u{27e7}?",
        "Open \u{27e6}12345678\u{27e7}",
    ] {
        assert!(drawn.iter().any(|t| t == want), "{want:?} in {drawn:?}");
    }
    // The accessible name of a button, a chip and a display is the text without the marks,
    // and each is drawn with them.
    for want in [
        "Id \u{27e6}12345678\u{27e7}",
        "Now \u{27e6}12345678\u{27e7}",
    ] {
        assert!(drawn.iter().any(|t| t == want), "{want:?} in {drawn:?}");
    }
    let tree = bound(&pkg, &scope);
    let names: Vec<_> = tree
        .iter()
        .filter_map(|id| tree.get(id))
        .filter_map(|n| n.a11y.name.clone())
        .collect();
    for want in ["Open 12345678", "Id 12345678", "Now 12345678"] {
        assert!(names.iter().any(|n| n == want), "{want:?} in {names:?}");
    }
    assert!(!names.iter().any(|n| n.contains('\u{27e6}')), "{names:?}");
}
