//! Which settings a skin may change (design 26 §4.9, S21).
//!
//! `settings.set` from a skin takes only keys on [`SKIN_SETTABLE`]: keys that change looks
//! or comfort, never safety. Every other key is changed only through the app's own settings
//! route. Among those, a key is *app-only* when it gates an action, weakens a confirmation
//! or sends the user's data to GOG; auth settings are also left out of the `settings`
//! source (§3.7).

/// The keys `settings.set` accepts from a skin in contract 1.0. The list only grows in
/// minor versions (§8).
pub const SKIN_SETTABLE: &[&str] = &[
    "gui.skin",
    "gui.mode",
    "gui.reduced_motion",
    "gui.big_screen",
    "download.limit",
];

/// Key prefixes that are app-only whatever the key: auth settings.
pub const APP_ONLY_PREFIXES: &[&str] = &["auth."];

/// Exact keys that are app-only.
///
/// `cloud_saves.writes` is the cloud-writes gate on `saves.push`/`saves.sync`. Today the
/// gate is only the `GOGO_CLOUD_WRITES=1` environment variable; the key is reserved here
/// so S21 covers it as soon as a settings route can change it. `gameplay.report_sessions`
/// sends the user's play sessions to GOG: only the app's [`APP_TOGGLES`] switch sets it.
pub const APP_ONLY: &[&str] = &["cloud_saves.writes", "gameplay.report_sessions"];

/// An app-only setting the app draws a switch for (`setting-toggle`, design 26 §5): the
/// words are the app's, so no skin can reword it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppToggle {
    pub key: &'static str,
    pub label: &'static str,
    pub hint: &'static str,
    /// What the app asks, in a dialog of its own, before turning it on: the switch only
    /// opens it, and only its confirm turns the setting on. `None`: a press turns it on.
    /// Turning it off is always one press.
    pub on_asks: Option<Consent>,
}

/// A question the app asks before an app-only setting is turned on. Cancel is the
/// default.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Consent {
    pub title: &'static str,
    pub body: &'static str,
    /// The confirm button.
    pub yes: &'static str,
}

/// The app-only settings `settings.set_app` takes, each a yes or no.
pub const APP_TOGGLES: &[AppToggle] = &[AppToggle {
    key: "gameplay.report_sessions",
    label: "Report play sessions to GOG",
    hint: "Off: GOG's total still shows here; sessions played while this is off are never sent.",
    on_asks: Some(Consent {
        title: "Report play sessions to GOG?",
        body: "gogo will send the time you play each game to your GOG account. Sessions \
               played while this was off are never sent. You can turn it off any time.",
        yes: "Turn on",
    }),
}];

/// The switch the app draws for `key`, if it draws one.
pub fn app_toggle(key: &str) -> Option<&'static AppToggle> {
    APP_TOGGLES.iter().find(|t| t.key == key)
}

/// Whether a skin may bind `settings.set` to `key` (S21). The validator rejects a route
/// that binds any other key.
pub fn skin_may_set(key: &str) -> bool {
    SKIN_SETTABLE.contains(&key)
}

/// Whether `key` is app-only: it gates an action, weakens a confirmation or sends the
/// user's data to GOG.
pub fn is_app_only(key: &str) -> bool {
    APP_ONLY.contains(&key) || APP_ONLY_PREFIXES.iter().any(|p| key.starts_with(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allow_list_is_exact() {
        assert!(skin_may_set("gui.mode"));
        assert!(skin_may_set("download.limit"));
        for key in [
            "download.workers",
            "auth.token_store",
            "gui",
            "gui.mode.x",
            "GUI.MODE",
            "",
        ] {
            assert!(!skin_may_set(key), "{key}");
        }
    }

    #[test]
    fn nothing_about_cloud_writes_is_skin_settable() {
        // S21: the cloud-writes gate must never become skin-settable.
        for key in SKIN_SETTABLE {
            assert!(!key.contains("cloud"), "{key}");
            assert!(!APP_ONLY.contains(key), "{key}");
        }
    }

    #[test]
    fn no_app_only_key_is_skin_settable() {
        assert!(is_app_only("auth.token_store"));
        assert!(is_app_only("cloud_saves.writes"));
        assert!(!skin_may_set("cloud_saves.writes"));
        assert!(is_app_only("gameplay.report_sessions"));
        assert!(!skin_may_set("gameplay.report_sessions"));
        for key in SKIN_SETTABLE {
            assert!(!is_app_only(key), "{key}");
        }
    }

    #[test]
    fn every_toggle_is_app_only() {
        for t in APP_TOGGLES {
            assert!(is_app_only(t.key), "{}", t.key);
            assert!(!skin_may_set(t.key), "{}", t.key);
        }
        // Sending the user's play to GOG is asked for in the app's own dialog.
        assert!(app_toggle("gameplay.report_sessions").is_some_and(|t| t.on_asks.is_some()));
        assert!(app_toggle("gui.mode").is_none());
    }
}
