//! Where `gogo mac-app` puts the app (#1220): what it says, and that a rebuild replaces
//! the one the game has. A fake Wine, and scratch folders only.
#![cfg(target_os = "macos")]

use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;

struct Mac {
    tmp: tempfile::TempDir,
}

impl Mac {
    fn new() -> Mac {
        let tmp = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap();
        let mac = Mac { tmp };
        let wine = mac.write(
            "wine/bin/wine",
            "#!/bin/sh\ncase \"$1\" in\n--version) echo wine-9.0-fake;;\n\
             wineboot) mkdir -p \"$WINEPREFIX/drive_c\" \"$WINEPREFIX/dosdevices\"\n\
             ln -sfn ../drive_c \"$WINEPREFIX/dosdevices/c:\";;\nesac\n",
        );
        std::fs::set_permissions(&wine, std::fs::Permissions::from_mode(0o755)).unwrap();
        mac.write(
            "depot/Game/goggame-1000000001.info",
            r#"{"name":"Game","rootGameId":"1000000001","playTasks":[{"type":"FileTask","category":"game","path":"Game.exe","isPrimary":true}]}"#,
        );
        mac.write("depot/Game/Game.exe", "MZ");
        for dir in ["one", "two"] {
            std::fs::create_dir_all(mac.at(dir)).unwrap();
        }
        mac
    }

    fn at(&self, path: &str) -> PathBuf {
        // As the program's current folder reads.
        self.tmp.path().canonicalize().unwrap().join(path)
    }

    fn write(&self, path: &str, text: &str) -> PathBuf {
        let path = self.at(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, text).unwrap();
        path
    }

    /// The title in the info file, as JSON text.
    fn title(&self, title: &str) {
        let info = self.at("depot/Game/goggame-1000000001.info");
        let text = std::fs::read_to_string(&info).unwrap();
        let text = text.replace(r#""name":"Game""#, &format!(r#""name":"{title}""#));
        std::fs::write(&info, text).unwrap();
    }

    /// `gogo mac-app` of the game in the folder `cwd`: the exit code, and its output with
    /// the scratch folder as `~`.
    fn build(&self, cwd: &str, args: &[&str]) -> (i32, String) {
        self.build_from("depot/Game", cwd, args)
    }

    fn build_from(&self, source: &str, cwd: &str, args: &[&str]) -> (i32, String) {
        let out = Command::new(env!("CARGO_BIN_EXE_gogo"))
            .arg("mac-app")
            .arg(self.at(source))
            .args([
                "--runtime",
                "path",
                "--renderer",
                "wined3d",
                "--runtime-path",
            ])
            .arg(self.at("wine"))
            .args(args)
            .current_dir(self.at(cwd))
            .env("HOME", self.at(""))
            .env("GOGO_HOME", self.at("gogo"))
            .env("GOGO_COMPAT_DIR", self.at("db"))
            .env("GOGO_TEST_APPLICATIONS", self.at("Applications"))
            .env_remove("GOGO_CONFIG")
            .env_remove("GOGO_LIBRARY_DIR")
            .stdin(std::process::Stdio::null())
            .output()
            .unwrap();
        let text = String::from_utf8(out.stderr).unwrap() + &String::from_utf8(out.stdout).unwrap();
        let root = self.at("");
        let root = root.to_str().unwrap().trim_end_matches('/');
        (out.status.code().unwrap(), text.replace(root, "~"))
    }
}

fn has(app: &Path) -> bool {
    app.join("Contents/Info.plist").is_file()
}

#[test]
fn a_rebuild_says_and_uses_the_apps_own_place() {
    let mac = Mac::new();
    let (code, said) = mac.build("one", &["--yes"]);
    assert_eq!(code, 0, "{said}");
    assert!(said.contains("gogo: building ~/one/Game.app\n"), "{said}");
    assert!(has(&mac.at("one/Game.app")));

    // Without --yes the plan comes first, and nothing is replaced.
    let mark = mac.write("one/Game.app/mark", "");
    let (code, said) = mac.build("two", &[]);
    assert_eq!(code, 7, "{said}");
    let line = "bundle:    ~/one/Game.app (replaces the app there)\n";
    assert!(said.contains(line), "{said}");
    let refused = "~/one/Game.app already exists — pass --yes to overwrite it";
    assert!(said.contains(refused), "{said}");
    assert!(mark.exists());

    let (code, said) = mac.build("two", &["--yes"]);
    assert_eq!(code, 0, "{said}");
    let line = "gogo: building ~/one/Game.app (replaces the app there)\n";
    assert!(said.contains(line), "{said}");
    assert!(!mark.exists() && has(&mac.at("one/Game.app")));

    // Another folder; a portable build is not a rebuild.
    let (_, said) = mac.build("two", &["--out", "."]);
    let alone = "~/one/Game.app is left alone: it and ~/two/Game.app use the same game files";
    assert!(said.contains(alone), "{said}");
    let (_, said) = mac.build("two", &["--portable"]);
    assert!(said.contains("bundle:    ~/two/Game.app\n"), "{said}");
    assert!(!said.contains("left alone"), "{said}");

    std::fs::remove_dir_all(mac.at("one")).unwrap();
    let (_, said) = mac.build("two", &[]);
    let gone = "gogo: this game's app was at ~/one/Game.app and isn't there now";
    assert!(said.contains(gone), "{said}");
    assert!(said.contains("bundle:    ~/two/Game.app\n"), "{said}");
    assert!(!mac.at("one").exists());
}

#[test]
fn an_app_of_something_else_needs_both_its_folder_and_its_name() {
    let mac = Mac::new();
    // A first build, onto an app gogo didn't make.
    let theirs = mac.write("one/Game.app/Contents/MacOS/theirs", "");
    let refused = "~/one/Game.app isn't this game's app, or can't be read, so it isn't replaced";
    let look = |args: &[&str]| {
        let (code, said) = mac.build("one", args);
        assert_eq!(code, 7, "{said}");
        assert!(said.contains(refused), "{said}");
        assert!(!said.contains("replaces the app there"), "{said}");
        assert!(theirs.exists());
    };
    for args in [
        &["--yes"][..],
        &[],
        &["--yes", "--out", "."],
        &["--yes", "--name", "Game"],
        &["--yes", "--portable"],
    ] {
        look(args);
    }

    // The game's own app in the same folder: --name alone goes beside it.
    let (code, said) = mac.build("two", &["--yes", "--out", "../one", "--name", "Mine"]);
    assert_eq!(code, 0, "{said}");
    look(&["--yes", "--name", "Game"]);
    // The recorded app became something else, and the build is run from its folder.
    std::fs::rename(mac.at("one/Mine.app"), mac.at("one/aside")).unwrap();
    std::fs::rename(mac.at("one/Game.app"), mac.at("one/Mine.app")).unwrap();
    std::fs::rename(mac.at("one/aside"), mac.at("two/Mine.app")).unwrap();
    let (code, said) = mac.build("one", &["--yes", "--name", "Mine"]);
    assert_eq!(code, 7, "{said}");
    assert!(said.contains("so it is left alone"), "{said}");
    let mark = mac.at("one/Mine.app/Contents/MacOS/theirs");
    assert!(mark.exists());

    let (code, said) = mac.build("one", &["--yes", "--out", ".", "--name", "Mine"]);
    assert_eq!(code, 0, "{said}");
    assert!(!mark.exists() && has(&mac.at("one/Mine.app")));
}

/// gogo knows the game of an installer it downloaded: with the game built before, another
/// game's app is refused before anything is installed.
#[test]
fn a_downloaded_installer_is_refused_before_it_runs() {
    let mac = Mac::new();
    let (code, said) = mac.build("one", &["--yes"]);
    assert_eq!(code, 0, "{said}");
    let downloads = mac.at("downloads").display().to_string();
    let dir = format!("[download]\ndir = \"{downloads}\"\n");
    mac.write("gogo/config.toml", &dir);
    mac.write("downloads/game/setup_game_1.0.exe", "MZ");
    mac.write(
        "gogo/state.json",
        r#"{"version":1,"installs":[{"product_id":1000000001,"product_title":"Game","file_id":"f","entry_id":"en1installer0","kind":"installer","version":"1.0","build_id":null,"size":2,"path":"game/setup_game_1.0.exe","installed_at":"2026-01-01T00:00:00Z"}]}"#,
    );
    let toml = mac.at("one/Game.app/Contents/Resources/gogo-launch.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, text.replace("1000000001", "7")).unwrap();

    let setup = "downloads/game/setup_game_1.0.exe";
    let refused = "~/one/Game.app isn't this game's app, or can't be read, so it isn't replaced";
    let check = |args: &[&str]| {
        let (code, said) = mac.build_from(setup, "one", args);
        assert_eq!(code, 7, "{said}");
        assert!(said.contains(refused), "{said}");
        assert!(!said.contains("replaces the app there"), "{said}");
        assert!(!said.contains("gogo: building"), "{said}");
        said
    };
    // The app gogo recorded became another game's.
    assert!(check(&["--yes"]).contains("so it is left alone"));
    // The game's own app is elsewhere, and the build would go onto the other one.
    let (code, said) = mac.build("two", &["--yes", "--out", ".", "--name", "Mine"]);
    assert_eq!(code, 0, "{said}");
    check(&["--yes", "--out", "."]);
}

/// The info file's title is whatever the game says (#1230).
#[test]
fn a_title_stays_in_the_folder() {
    for (title, name) in [
        ("../two/Theirs", "-two-Theirs"),
        ("<two>/Theirs", "Theirs"),
        ("A: B\\n\\u001b[31m", "A - B [31m"),
    ] {
        let mac = Mac::new();
        let theirs = mac.write("two/Theirs.app/Contents/MacOS/theirs", "");
        let two = mac.at("two");
        let title = title.replace("<two>", two.to_str().unwrap());
        let name = match name {
            "Theirs" => title.replace('/', "-"),
            name => name.to_string(),
        };
        mac.title(&title);
        let (code, said) = mac.build("one", &["--yes"]);
        assert_eq!(code, 0, "{said}");
        let app = mac.at("one").join(format!("{name}.app"));
        assert!(has(&app), "{said}");
        assert!(theirs.exists());
        assert_eq!(std::fs::read_dir(&two).unwrap().count(), 1);
    }
}

#[test]
fn a_rebuild_keeps_a_name_a_title_no_longer_gives() {
    let mac = Mac::new();
    mac.title("A: B");
    let (code, said) = mac.build("one", &["--yes"]);
    assert_eq!(code, 0, "{said}");
    // As an earlier gogo named it.
    let old = mac.at("one/A: B.app");
    std::fs::rename(mac.at("one/A - B.app"), &old).unwrap();
    let state = mac.at("gogo/games/1000000001/state.toml");
    let text = std::fs::read_to_string(&state).unwrap();
    std::fs::write(&state, text.replace("A - B.app", "A: B.app")).unwrap();

    for args in [
        &["--yes"][..],
        &["--yes", "--out", "../one", "--name", "A: B"],
    ] {
        let mark = mac.write("one/A: B.app/mark", "");
        let (code, said) = mac.build("two", args);
        assert_eq!(code, 0, "{said}");
        assert!(!mark.exists() && has(&old), "{said}");
        assert_eq!(std::fs::read_dir(mac.at("one")).unwrap().count(), 1);
    }
    // A new app doesn't get such a name.
    let (code, said) = mac.build("two", &["--out", ".", "--name", "../A"]);
    assert_eq!(code, 7, "{said}");
    assert!(said.contains("`--name='../A'` can't be used"), "{said}");
}
