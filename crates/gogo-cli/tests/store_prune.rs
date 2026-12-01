//! `runtimes prune` and `renderers prune` of a target that is no name in the store.

use std::process::Command;

#[test]
fn a_path_like_prune_target_is_a_usage_error_and_deletes_nothing() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    let cached = home.join("runtimes/ge-proton/V1");
    std::fs::create_dir_all(&cached).unwrap();
    for (shelf, target) in [
        ("runtimes", ".."),
        ("runtimes", ""),
        ("renderers", ".."),
        ("runtimes", "ge-proton/.."),
    ] {
        let out = Command::new(env!("CARGO_BIN_EXE_gogo"))
            .args([shelf, "prune", target])
            .env("GOGO_HOME", &home)
            .env_remove("GOGO_CONFIG")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&out.stderr);
        assert_eq!(out.status.code(), Some(2), "{shelf} {target:?}: {said}");
        let wanted = format!("'{target}' is not something in the store");
        assert!(said.contains(&wanted), "{said}");
        assert!(cached.is_dir(), "{shelf} {target:?}");
    }
}
