//! `gogo logout` with the file store, in a home of its own: the exit code, and what a
//! `--purge-state` that could not delete everything says. `--all-stores` also opens the
//! OS keyring, which a test must not touch, so its behaviour is tested in `gogo-core`
//! (`auth::sign_out`) with stores of its own.

use std::path::Path;
use std::process::{Command, Output};

fn logout(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gogo"))
        .arg("logout")
        .args(args)
        .env("GOGO_HOME", home)
        .env("GOGO_TOKEN_STORE", "file")
        .env_remove("GOGO_CONFIG")
        .output()
        .unwrap()
}

fn put(path: &Path) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, "made up").unwrap();
}

#[test]
fn logout_clears_the_tokens_and_exits_0() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    put(&home.join("tokens.json"));
    put(&home.join("cache/products/1.json"));
    let out = logout(&home, &[]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!home.join("tokens.json").exists());
    // Without `--purge-state` what was cached stays.
    assert!(home.join("cache/products/1.json").is_file());
}

#[test]
fn a_purge_that_leaves_something_behind_exits_1_and_says_so() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    put(&home.join("tokens.json"));
    put(&home.join("cache/products/1.json"));
    put(&home.join("comet/username"));
    // A folder where the file of download records should be: it can't be deleted as one.
    std::fs::create_dir_all(home.join("state.json")).unwrap();
    let out = logout(&home, &["--purge-state"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(
        said.contains("could not delete the download records"),
        "{said}"
    );
    assert!(said.contains("left 1 of 5"), "{said}");
    // No path in it.
    assert!(!said.contains(home.to_str().unwrap()), "{said}");
    // The sign-in and the rest of the purge are done all the same.
    assert!(String::from_utf8_lossy(&out.stdout).contains("logged out"));
    assert!(!home.join("tokens.json").exists());
    assert!(!home.join("cache/products").exists());
    assert!(!home.join("comet/username").exists());
}

#[test]
fn a_complete_purge_exits_0() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    put(&home.join("tokens.json"));
    put(&home.join("state.json"));
    put(&home.join("cache/products/1.json"));
    let out = logout(&home, &["--purge-state"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!home.join("state.json").exists());
    assert!(!home.join("cache/products").exists());
}
