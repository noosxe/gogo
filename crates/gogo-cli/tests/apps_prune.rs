//! `apps list` and `apps prune` of a Mac game whose `.app` was moved (#1183), and how
//! `apps show` says to update a game (#1216).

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

/// A Mac game's commands, and a Linux game's as they were, on the same files. On Linux a
/// game without a launch file is a build that failed: nothing of a Mac there.
#[test]
fn show_names_the_commands_that_update_the_game() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path();
    let game = home.join("gogo/games/1207659013");
    std::fs::create_dir_all(game.join("game")).unwrap();
    std::fs::write(
        game.join("game/goggame-1207659013.info"),
        r#"{"gameId":"1207659013","rootGameId":"1207659013","name":"Game","buildId":"11","playTasks":[]}"#,
    )
    .unwrap();
    std::fs::write(
        game.join("game/goggame-7.info"),
        r#"{"gameId":"7","rootGameId":"1207659013","name":"DLC\nupdate: reboot\u001b[8m","playTasks":[]}"#,
    )
    .unwrap();
    let build = |id: &str, day: &str| {
        let build = serde_json::json!({"build_id": id, "product_id": "1207659013",
            "os": "windows", "branch": null, "version_name": format!("v{id}"), "tags": [],
            "public": true, "date_published": format!("2026-01-{day}T00:00:00Z"),
            "generation": 2, "urls": []});
        serde_json::from_value(build).unwrap()
    };
    let listed = |builds| {
        let listing = gogo::gog::builds::Listing {
            total_count: 2,
            builds,
            with_password: false,
        };
        let windows = gog_warp::content_system::types::Platform::Windows;
        let at = "2026-02-01T00:00:00Z".parse().unwrap();
        let cache = home.join("gogo/cache");
        gogo::gog::builds::write_cache(&cache, windows, 1207659013, &listing, at).unwrap();
    };
    let show = || {
        let (code, said) = gogo(home, &["apps", "show", "1207659013"]);
        assert_eq!(code, Some(0), "{said}");
        let from = said.find("  build:").expect(&said);
        let to = said.find("  dlc:").expect(&said);
        said[from..to].to_string()
    };
    let json = || {
        let (_, said) = gogo(home, &["apps", "show", "1207659013", "--json"]);
        let app: serde_json::Value = serde_json::from_str(&said).expect(&said);
        app["build"].clone()
    };

    listed(vec![build("22", "20"), build("11", "10")]);
    let installed = "  build:       installed v11 (build 11, default branch, 2026-01-10)\n";
    let newest = "               newest: v22 is newer (checked 2026-02-01)";
    let mac = format!(
        "{installed}{newest} (gogo builds 1207659013 refreshes)\n               \
             update: gogo depot 1207659013 --dlc 7 && gogo mac-app 1207659013 --yes\n               \
             gogo doesn't know this game's language: add --language <code> if it isn't English\n               \
             the app is missing: the new one goes into the folder you run this in\n"
    );
    let linux = format!(
        "{installed}{newest} (gogo builds --installed refreshes)\n               \
             update: gogo linux-app 1207659013 --yes\n"
    );
    let here = if cfg!(target_os = "linux") {
        &linux
    } else {
        &mac
    };
    assert_eq!(&show(), here);
    let before = json();
    std::fs::write(game.join("gogo-launch.toml"), "").unwrap();
    assert_eq!(show(), linux);
    assert_eq!(json(), before);
    listed(vec![build("22", "20")]);
    assert_eq!(
        show(),
        "  build:       installed 11\n               installed build is no longer listed: dlc add \
         and an update can't fetch its files (checked 2026-02-01)\n               newest: v22 \
         (checked 2026-02-01)\n               rebuild: gogo linux-app 1207659013 --yes\n"
    );
    // Of the game's own files, so anything.
    std::fs::remove_file(game.join("gogo-launch.toml")).unwrap();
    let bad = r"x\nupdate: reboot\u001b[8m";
    let state = format!(
        "schema = 1\ngogid = \"1207659013\"\ntitle = \"{bad}\"\nbundle = \"/{bad}.app\"\n\
         runtime = \"{bad}\"\nrenderer = \"{bad}\"\nstamp = \"s\"\ngogo_version = \"0\"\n"
    );
    std::fs::write(game.join("state.toml"), state).unwrap();
    let (_, said) = gogo(home, &["apps", "show", "1207659013"]);
    let escaped = r"\u{a}update: reboot\u{1b}[8m";
    assert!(
        said.starts_with(&format!("1207659013 x{escaped}\n")),
        "{said}"
    );
    assert!(said.contains(&format!("DLC{escaped} (7)")), "{said}");
    // The title, the app, the runtime, the renderer and the DLC.
    assert_eq!(said.matches(escaped).count(), 5, "{said}");
    assert!(!said.contains('\u{1b}'), "{said}");
}

/// GOG's version, and one a game wrote into its record, can't forge a row.
#[test]
fn a_version_in_the_list_is_only_text() {
    let dir = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
    let home = dir.path();
    let game = home.join("gogo/games/1207659013");
    std::fs::create_dir_all(game.join("prefix")).unwrap();
    let state = format!(
        "schema = 1\ngogid = \"1207659013\"\ntitle = \"Game\"\nbundle = \"{}\"\n\
         runtime = \"wine/1\"\nrenderer = \"wined3d\"\nstamp = \"s\"\ngogo_version = \"0\"\n",
        home.join("out/Game.app").display()
    );
    std::fs::write(game.join("state.toml"), state).unwrap();
    let record = "schema = 1\nlane = \"installer\"\nversion = \"1.0\"\n";
    std::fs::write(game.join("prefix/.gogo-content.toml"), record).unwrap();
    let product = serde_json::json!({"id": 1207659013, "title": "Game", "downloads":
        {"installers": [{"id": "x", "os": "windows", "language": "en",
            "version": "2.0\u{1b}[2K\nforged"}]}});
    let products = home.join("gogo/cache/products");
    std::fs::create_dir_all(&products).unwrap();
    std::fs::write(products.join("1207659013.json"), product.to_string()).unwrap();
    for dir in [home.join("gogo"), home.join("gogo/cache"), products] {
        let private = std::os::unix::fs::PermissionsExt::from_mode(0o700);
        std::fs::set_permissions(dir, private).unwrap();
    }
    let (code, said) = gogo(home, &["apps", "list"]);
    assert_eq!(code, Some(0), "{said}");
    assert!(said.contains("1.0 ↑ 2.0\\u{1b}[2K\\u{a}forged"), "{said}");
    assert!(!said.contains('\u{1b}'), "{said}");
}
