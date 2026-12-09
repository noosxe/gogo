//! Test runs never reach the real sound devices (#1056).
//!
//! `scripts/dev-run.sh`, the cargo runner for test binaries (`.cargo/config.toml`),
//! sets a dead sound server and null devices in every test process. This test
//! fails when that is gone, so a process a test spawns (Wine, a game stub, a
//! helper) cannot play on the developer's speakers.

use std::os::unix::net::UnixStream;
use std::path::Path;

/// Inside a Nix sandbox build there is no sound server to reach and `.cargo/` is
/// not in the source (`nix/rust-common.nix`), so the runner is not there either.
/// `nix develop` also exports `NIX_BUILD_TOP`, but it sets `IN_NIX_SHELL`: a dev
/// shell is not a build, and must not skip.
fn in_nix_build() -> bool {
    std::env::var_os("NIX_BUILD_TOP").is_some() && std::env::var_os("IN_NIX_SHELL").is_none()
}

fn var(name: &str) -> String {
    std::env::var(name).unwrap_or_default()
}

#[test]
fn the_test_process_has_the_no_audio_guard() {
    if in_nix_build() {
        eprintln!("skipped: inside a Nix build (no sound server, no runner)");
        return;
    }
    let how = "Run the tests through cargo from the repository root, in the dev shell \
        (`nix develop -c cargo nextest run`): `.cargo/config.toml` makes `scripts/dev-run.sh` \
        the runner, and it sets the guard. Do not override the runner or run the test binary directly.";
    assert_eq!(
        var("GOGO_TEST_AUDIO_GUARD"),
        "1",
        "the no-audio guard is missing. {how}"
    );
    assert!(
        var("PULSE_SERVER").starts_with("unix:/nonexistent/"),
        "PULSE_SERVER is {:?}, not a dead socket. {how}",
        var("PULSE_SERVER")
    );
    assert!(
        var("PIPEWIRE_REMOTE").starts_with("/nonexistent/"),
        "PIPEWIRE_REMOTE is {:?}. {how}",
        var("PIPEWIRE_REMOTE")
    );
    assert_eq!(var("SDL_AUDIODRIVER"), "dummy", "{how}");
    assert_eq!(var("AUDIODEV"), "null", "{how}");
    for name in ["PULSE_CLIENTCONFIG", "ALSA_CONFIG_PATH"] {
        let path = var(name);
        assert!(
            Path::new(&path).is_file(),
            "{name} is {path:?}, not a file. {how}"
        );
    }
    let client = std::fs::read_to_string(var("PULSE_CLIENTCONFIG")).unwrap();
    assert!(
        client.lines().any(|l| l.trim() == "autospawn = no"),
        "pulse client config would autospawn"
    );
}

#[test]
fn the_dead_sound_server_is_not_reachable() {
    if in_nix_build() {
        return;
    }
    let server = var("PULSE_SERVER");
    let socket = server.strip_prefix("unix:").unwrap_or(&server);
    assert!(
        UnixStream::connect(socket).is_err(),
        "{socket:?} accepted a connection: the guard must point at nothing"
    );
}
