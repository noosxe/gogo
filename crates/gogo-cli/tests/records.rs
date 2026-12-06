//! A state.json that can't be read: commands refuse it and leave it, and only
//! `verify --rebuild --reset-records` moves it aside (design 06 §2a).

use std::path::Path;
use std::process::{Command, Output};

fn gogo(home: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gogo"))
        .args(args)
        .env("GOGO_HOME", home)
        .env("GOGO_TOKEN_STORE", "file")
        .env_remove("GOGO_CONFIG")
        .output()
        .unwrap()
}

#[test]
fn verify_refuses_a_corrupt_file_and_reset_records_moves_it_aside() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("state.json"), "{not json").unwrap();

    let out = gogo(&home, &["verify", "--all"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("state.json"), "{said}");
    assert!(said.contains("--reset-records"), "{said}");
    assert_eq!(
        std::fs::read_to_string(home.join("state.json")).unwrap(),
        "{not json"
    );

    // The reset needs `--rebuild`.
    assert_eq!(
        gogo(&home, &["verify", "--reset-records"]).status.code(),
        Some(2)
    );

    let out = gogo(&home, &["verify", "--rebuild", "--reset-records"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(!home.join("state.json").exists());
    let kept: Vec<_> = std::fs::read_dir(&home)
        .unwrap()
        .flatten()
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("state.json.bad-")
        })
        .collect();
    assert_eq!(kept.len(), 1);
    assert_eq!(
        std::fs::read_to_string(kept[0].path()).unwrap(),
        "{not json"
    );
}

#[test]
fn a_command_that_builds_its_context_exits_1_on_a_bad_file() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("state.json"), "{not json").unwrap();
    let out = gogo(&home, &["builds", "1"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(said.contains("state.json"), "{said}");
    assert_eq!(
        std::fs::read_to_string(home.join("state.json")).unwrap(),
        "{not json"
    );
}

#[test]
fn rebuild_without_reset_leaves_a_bad_file_alone() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    std::fs::write(home.join("state.json"), "{not json").unwrap();
    let out = gogo(&home, &["verify", "--rebuild"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert_eq!(
        std::fs::read_to_string(home.join("state.json")).unwrap(),
        "{not json"
    );
    // A readable file is not moved by the reset.
    std::fs::write(home.join("state.json"), r#"{"installs":[]}"#).unwrap();
    let out = gogo(&home, &["verify", "--rebuild", "--reset-records"]);
    assert_eq!(out.status.code(), Some(0), "{out:?}");
    assert!(String::from_utf8_lossy(&out.stdout).contains("nothing moved"));
    assert!(home.join("state.json").is_file());
}

#[test]
fn a_directory_or_a_fifo_is_refused_through_the_cli() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    std::fs::create_dir_all(home.join("state.json")).unwrap();
    let out = gogo(&home, &["verify", "--all"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(home.join("state.json").is_dir());
    std::fs::remove_dir(home.join("state.json")).unwrap();

    let fifo = home.join("state.json");
    assert!(
        Command::new("mkfifo")
            .arg(&fifo)
            .status()
            .unwrap()
            .success(),
        "mkfifo"
    );
    // It must return, not wait for a writer.
    let out = gogo(&home, &["verify", "--all"]);
    assert_eq!(out.status.code(), Some(1), "{out:?}");
}
