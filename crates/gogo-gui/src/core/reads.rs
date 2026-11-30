//! One game as `gogo linux-app` reads it back, from local files only: nothing here
//! writes, takes a lock or asks the network. What a skin may not see (secrets, folders
//! outside home) is taken out here (design 26 §3.7).

use gogo::linuxapp::galaxy_switch::{self, Source};
use gogo::linuxapp::game::ConfValues;
use gogo::linuxapp::{envargs, game, manage, setup};
use gogo::macapp::catalog;
use gogo::macapp::compat::{DisplayMode, Hdr, Os};
use gogo::macapp::launch::GameDirs;
use gogo::macapp::renderer::Renderer;

use super::local::{Runner, Unread, is_path};
use super::text;

/// What a runtime or renderer given by its folder is called: the folder is not shown.
pub(super) const CUSTOM: &str = "custom path";

/// `None` when the game isn't built by `linux-app`.
pub(super) fn runner(id: u64) -> Result<Option<Runner>, Unread> {
    let gogid = id.to_string();
    let report = manage::compat(&gogid).map_err(|_| Unread)?;
    let Some(renderer) = report.renderer else {
        return Ok(None);
    };
    let dirs = GameDirs::for_game(&gogid).map_err(|_| Unread)?;
    let conf = ConfValues::read(&dirs.launch_conf).ok();
    let tree = game::read_launch_toml(&dirs)
        .ok()
        .and_then(|(t, _)| t.tree_name());
    // The scan is for builds that never recorded whether they ship the Galaxy SDK.
    let galaxy = galaxy_switch::view(&gogid, &dirs, tree.as_deref(), true).ok_or(Unread)?;

    let renderer = reference(&renderer.effective).0;
    let renderer_options = with_current(
        Renderer::on(Os::Linux).iter().map(|r| r.id().to_string()),
        &renderer,
    );
    let (runtime_id, runtime_version) = match report.runtime.as_deref() {
        Some(r) => {
            let (id, version) = reference(r);
            let version = version
                .or_else(|| setup::pinned_version(&id).map(str::to_string))
                .unwrap_or_default();
            (id, version)
        }
        None => (String::new(), String::new()),
    };
    let runtime_options = with_current(
        catalog::entries()
            .iter()
            .filter(|e| {
                e.runs_on_os(catalog::Os::Linux) && matches!(e.kind, catalog::Kind::Proton { .. })
            })
            .map(|e| e.id.to_string()),
        &runtime_id,
    );
    let effective = &report.effective;
    let mode = effective.display.as_ref().map(|d| d.value).or_else(|| {
        conf.as_ref()
            .and_then(|c| DisplayMode::from_key(c.get("DISPLAY_MODE")))
    });
    Ok(Some(Runner {
        renderer,
        renderer_options,
        runtime_id,
        runtime_version,
        runtime_options,
        wayland: mode == Some(DisplayMode::Wayland),
        hdr: matches!(
            effective.hdr.as_ref().map(|h| h.value),
            Some(Hdr::On | Hdr::Force)
        ),
        monitor: effective.monitor.as_ref().map(|m| m.value.clone()),
        galaxy_own: (galaxy.source == Source::Own).then_some(galaxy.wanted),
        // A launch never downloads Comet: without one it starts the game alone.
        galaxy_on: galaxy.wanted && galaxy.comet.is_some(),
        comet: galaxy.comet.is_some(),
        wrapper: effective
            .wrapper
            .as_ref()
            .filter(|w| envargs::check_wrapper(&w.value).is_ok())
            .map(|w| text::words(&w.value))
            .unwrap_or_default(),
        args: effective
            .extra_args
            .as_ref()
            .map(|a| text::words(&a.value))
            .unwrap_or_default(),
    }))
}

/// A `<id>[/<version>]` ref taken apart; a folder of the user's own has no name.
fn reference(r: &str) -> (String, Option<String>) {
    if is_path(r) {
        return (CUSTOM.to_string(), None);
    }
    match r.split_once('/') {
        Some((id, version)) => (id.to_string(), Some(version.to_string())),
        None => (r.to_string(), None),
    }
}

/// The choices, with the current one first if it is none of them.
fn with_current(options: impl Iterator<Item = String>, current: &str) -> Vec<String> {
    let mut options: Vec<String> = options.collect();
    if !current.is_empty() && !options.iter().any(|o| o == current) {
        options.insert(0, current.to_string());
    }
    options
}
