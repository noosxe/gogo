//! The desktop entry the Linux package installs (design 24 §7) names the window by its
//! app id, so a launcher shows the running window under it.

use super::APP_ID;

const ENTRY: &str = include_str!("../../assets/linux/gogo-gui.desktop");

fn value(key: &str) -> Option<&'static str> {
    ENTRY
        .lines()
        .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
}

#[test]
fn desktop_entry_matches_the_window() {
    for key in ["StartupWMClass", "Icon", "Exec", "TryExec"] {
        assert_eq!(value(key), Some(APP_ID), "{key}");
    }
}
