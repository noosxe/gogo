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

#[test]
fn update_wants_a_game_or_all() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let out = gogo(dir.path(), &["update"]);
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(
        String::from_utf8_lossy(&out.stderr),
        "gogo: name a game, or use --all for every game you downloaded\n"
    );
}

/// With its disk not connected, every installer looks deleted.
#[test]
fn update_all_stops_without_the_download_folder() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path().join("home");
    let downloads = dir.path().join("disk/games");
    std::fs::create_dir_all(&home).unwrap();
    let set = ["config", "set", "download.dir", downloads.to_str().unwrap()];
    assert!(gogo(&home, &set).status.success());
    let state = serde_json::json!({"schema": 1, "installs": [{"product_id": 7, "file_id": "a",
        "entry_id": "a", "kind": "installer", "version": "1.0", "size": 1, "path": "Game/a",
        "installed_at": "2026-01-01T00:00:00Z"}]});
    std::fs::write(home.join("state.json"), state.to_string()).unwrap();
    let out = gogo(&home, &["update", "--all"]);
    let said = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(1), "{said}");
    assert!(
        said.contains("connect it. Otherwise gogo update <id> downloads"),
        "{said}"
    );
    assert!(!downloads.exists());
}
