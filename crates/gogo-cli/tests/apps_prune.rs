//! `apps list` and `apps prune` of a Mac game whose `.app` was moved (#1183).

use std::path::Path;
use std::process::Command;

fn gogo(home: &Path, args: &[&str]) -> (Option<i32>, String) {
    let out = Command::new(env!("CARGO_BIN_EXE_gogo"))
        .args(args)
        .env("HOME", home)
        .env("GOGO_HOME", home.join("gogo"))
        .env(
            "GOGO_TEST_APPLICATIONS",
            std::env::join_paths([home.join("Applications"), home.join("Own")]).unwrap(),
        )
        .env_remove("GOGO_CONFIG")
        .stdin(std::process::Stdio::null())
        .output()
        .unwrap();
    let said = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&said).into_owned(),
    )
}

#[test]
fn a_prune_never_takes_a_game_whose_app_may_be_elsewhere() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path();
    let game = home.join("gogo/games/1207659013");
    let save = game.join("prefix/drive_c/users/u/save.dat");
    std::fs::create_dir_all(save.parent().unwrap()).unwrap();
    std::fs::write(&save, "save").unwrap();
    let state = format!(
        "schema = 1\ngogid = \"1207659013\"\ntitle = \"Game\"\nbundle = \"{}\"\n\
         runtime = \"wine/1\"\nrenderer = \"wined3d\"\nstamp = \"s\"\ngogo_version = \"0\"\n",
        home.join("out/Game.app").display()
    );
    std::fs::write(game.join("state.toml"), &state).unwrap();

    let (code, said) = gogo(home, &["apps", "list"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("mac-app setup <gogid> --bundle"), "{said}");
    assert!(!said.contains("prune"), "{said}");

    let (code, said) = gogo(home, &["apps", "prune", "--orphaned", "--yes"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("skipped 1207659013 Game"), "{said}");
    assert!(said.contains("may have been moved"), "{said}");
    assert!(said.contains("gogo apps remove 1207659013"), "{said}");
    assert!(save.is_file());

    // Without --yes the same is said before the question, which nobody answers here.
    let (code, said) = gogo(home, &["apps", "prune", "--orphaned"]);
    assert_eq!(code, Some(2), "{said}");
    assert!(said.contains("may have been moved"), "{said}");
    assert!(save.is_file());

    // In an Applications folder it is there, and listing it writes nothing.
    let app = home.join("Applications/Game.app/Contents");
    for sub in ["MacOS", "Resources"] {
        std::fs::create_dir_all(app.join(sub)).unwrap();
    }
    let write = |path: &str, text: &str| std::fs::write(app.join(path), text).unwrap();
    write(
        "Info.plist",
        "<key>CFBundleExecutable</key><string>Game</string>",
    );
    write("MacOS/Game", "");
    write("Resources/launch.conf", "");
    write(
        "Resources/gogo-launch.toml",
        "schema = 1\ngogid = \"1207659013\"\ntitle = \"Game\"\nruntime = \"wine/1\"\n\
         renderer = \"wined3d\"\nexe = 'C:\\g.exe'\nworkdir = 'C:\\'\n\
         [gogo]\npath = \"/gogo\"\nstate = \"/nowhere\"\n",
    );
    let (_, said) = gogo(home, &["apps", "list"]);
    assert!(said.contains("present"), "{said}");
    let (_, said) = gogo(home, &["apps", "prune", "--orphaned"]);
    assert!(said.contains("nothing to prune"), "{said}");
    // So it is with one in each folder; `show` names both.
    let copied = Command::new("cp")
        .arg("-R")
        .args([home.join("Applications"), home.join("Own")])
        .status();
    assert!(copied.unwrap().success());
    let (_, said) = gogo(home, &["apps", "list"]);
    assert!(said.contains("present"), "{said}");
    let (_, said) = gogo(home, &["apps", "prune", "--orphaned", "--yes"]);
    assert!(said.contains("nothing to prune"), "{said}");
    let (_, said) = gogo(home, &["apps", "show", "1207659013"]);
    for folder in ["Applications", "Own"] {
        let app = home.join(folder).join("Game.app").display().to_string();
        assert!(said.contains(&app), "{said}");
    }
    let kept = std::fs::read_to_string(game.join("state.toml")).unwrap();
    assert_eq!(kept, state);

    // A portable one is not for `setup`, which refuses it.
    std::fs::rename(game.join("state.toml"), home.join("kept")).unwrap();
    let marker = format!("stamp=s\nbundle={}\n", home.join("out/P.app").display());
    std::fs::write(game.join("portable"), marker).unwrap();
    let (_, said) = gogo(home, &["apps", "list"]);
    assert!(said.contains("back to where it was"), "{said}");
    assert!(!said.contains("mac-app setup"), "{said}");
    std::fs::rename(home.join("kept"), game.join("state.toml")).unwrap();

    // Named on purpose, it goes even when its app isn't found.
    std::fs::remove_dir_all(home.join("Applications")).unwrap();
    std::fs::remove_dir_all(home.join("Own")).unwrap();
    let (code, said) = gogo(home, &["apps", "remove", "1207659013", "--yes"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(!game.exists());
}
