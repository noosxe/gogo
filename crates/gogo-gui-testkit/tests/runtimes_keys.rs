//! "Install latest" on the Runtimes page is a main key only while there is something new to
//! fetch, on every built-in skin (issue #1048).

use gogo_gui_testkit::{FixtureScope, built_in};
use gogo_skin::ir::Paint;
use gogo_skin::{Binding, Mode, UiState};

#[test]
fn install_latest_is_a_main_key_only_when_the_latest_is_not_cached() {
    let mut scope = FixtureScope::new();
    scope.set_route("runtimes", None);
    for skin in [
        gogo_skins::default(),
        gogo_skins::INSTRUMENT,
        gogo_skins::SLAB,
    ] {
        let pkg = built_in(skin);
        let ui = UiState::defaults(&pkg.manifest);
        let binding = Binding {
            scope: &scope,
            ui: &ui,
            mode: Mode::Light,
            default: None,
        };
        let tree = pkg
            .bind("runtimes", &binding)
            .unwrap_or_else(|e| panic!("{}: {e:?}", skin.name))
            .tree;
        let key = |id: &str| -> Paint {
            let name = format!("Install latest {id}");
            let keys: Vec<_> = tree
                .iter()
                .filter_map(|n| tree.get(n))
                .filter(|n| n.a11y.name.as_deref() == Some(name.as_str()))
                .collect();
            assert_eq!(keys.len(), 1, "{}: {name}", skin.name);
            keys[0].paint.clone()
        };
        // Nothing cached, an older version cached, the latest cached.
        let (none, older, latest) = (key("d7vk"), key("vkd3d"), key("dxvk"));
        assert_eq!(none.fill, older.fill, "{}", skin.name);
        assert_ne!(none.fill, latest.fill, "{}", skin.name);
    }
}
