//! The binary's commands that open no window (design 24 §5, design 25 §8). `--render-png`
//! must draw what the committed goldens hold (design 08 §7).

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use gogo_gui_testkit::golden::{self, GOLDEN_TOLERANCE};

fn gui(args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_gogo-gui"))
        .args(args)
        // The tests' own run has no skin folder.
        .env_remove("GOGO_HOME")
        .output()
        .expect("gogo-gui runs")
}

fn text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

fn goldens() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../gogo-gui-testkit/tests/goldens")
}

/// The built-in skin written out as a folder, with `edit` applied to one file.
fn skin(dir: &Path, edit: Option<(&str, &str)>) -> PathBuf {
    let root = dir.join("default");
    for (path, data) in gogo_skins::default().files {
        let mut data = data.to_vec();
        if let Some((file, extra)) = edit
            && file == *path
        {
            data.extend_from_slice(extra.as_bytes());
        }
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().expect("a file in a folder")).expect("folders");
        std::fs::write(path, data).expect("a write");
    }
    root
}

/// What `--list-skins` printed after the built-in skins, which come first.
fn installed_lines(run: &Output) -> Vec<String> {
    let listed = String::from_utf8_lossy(&run.stdout);
    let mut lines = listed.lines();
    for built_in in gogo_skins::builtin() {
        let line = lines.next().unwrap_or_default();
        assert!(
            line.starts_with(&format!("{}\t", built_in.name)) && line.ends_with("\tbuilt-in"),
            "{line:?} for {}",
            built_in.name
        );
    }
    lines.map(str::to_owned).collect()
}

#[test]
fn check_skin_passes_every_built_in_skin_without_a_warning() {
    let skins = Path::new(env!("CARGO_MANIFEST_DIR")).join("../gogo-skins/skins");
    for built_in in gogo_skins::builtin() {
        let run = gui(&["--check-skin", text(&skins.join(built_in.name))]);
        assert_eq!(run.status.code(), Some(0), "{run:?}");
        let summary = String::from_utf8_lossy(&run.stdout);
        assert!(summary.contains(": 0 errors, 0 warnings"), "{summary}");
    }
}

#[test]
fn render_png_draws_the_goldens() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden");
    let mut failures = Vec::new();
    let shells = gogo_skins::builtin()
        .iter()
        .flat_map(|s| [(s.name, "shell", "1"), (s.name, "shell", "2")]);
    // A route other than `shell` is drawn inside the shell too, as the testkit's page
    // scenes are.
    let pages = [("instrument", "queue", "1"), ("slab", "queue", "1")];
    for (skin, route, scale) in shells.chain(pages) {
        let name = format!("{skin}-{route}@{scale}x");
        let png = dir.path().join(format!("{name}.png"));
        let run = gui(&[
            "--render-png",
            text(&png),
            "--route",
            route,
            "--scale",
            scale,
            "--skin",
            skin,
        ]);
        assert!(run.status.success(), "{name}: {run:?}");
        let actual = golden::load_png(&png).expect("a PNG");
        let want = golden::load_png(&goldens().join(format!("{name}.png"))).expect("a golden");
        // Never writes the golden, whatever the environment says.
        match golden::compare(&out, &name, &want, &actual, &GOLDEN_TOLERANCE) {
            Ok(diff) => println!("{name}: {diff}"),
            Err(e) => failures.push(e.to_string()),
        }
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

/// The fictional data starts on its game, so naming that route changes nothing.
#[test]
fn render_png_draws_a_named_route_inside_the_shell() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let png = dir.path().join("out.png");
    let drawn = |route: &str| {
        let run = gui(&["--render-png", text(&png), "--route", route]);
        assert!(run.status.success(), "{route}: {run:?}");
        golden::load_png(&png).expect("a PNG")
    };
    let shell = drawn("shell");
    let (game, about) = (drawn("game"), drawn("about"));
    assert!(game.rgba == shell.rgba, "game is not drawn as the shell is");
    assert!(about.rgba != shell.rgba, "about is not drawn");
    // The top of the Default skin's sidebar, the same on every route.
    let corner = |image: &gogo_ui_scene::Image| -> Vec<u8> {
        let row = image.width as usize * 4;
        let rows = image.rgba.chunks(row).take(110);
        rows.flat_map(|r| &r[..200 * 4]).copied().collect()
    };
    assert!(
        corner(&about) == corner(&shell),
        "about has no shell around it"
    );

    let run = gui(&["--render-png", text(&png), "--route", "nowhere"]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("there is no route `nowhere`"));
}

#[test]
fn render_png_takes_a_skin_folder() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let skin = skin(dir.path(), None);
    let png = dir.path().join("out.png");
    let run = gui(&["--render-png", text(&png), "--skin", text(&skin)]);
    assert!(run.status.success(), "{run:?}");
    let actual = golden::load_png(&png).expect("a PNG");
    let want = golden::load_png(&goldens().join("default-shell@1x.png")).expect("a golden");
    let out = Path::new(env!("CARGO_TARGET_TMPDIR")).join("golden");
    golden::compare(&out, "folder", &want, &actual, &GOLDEN_TOLERANCE).expect("the same skin");
}

#[test]
fn render_png_takes_a_skin_name() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let png = dir.path().join("out.png");
    let run = gui(&["--render-png", text(&png), "--skin", "default"]);
    assert!(run.status.success(), "{run:?}");

    // A name is never taken for a folder, and a fictional run without GOGO_HOME has
    // none installed.
    let run = gui(&["--render-png", text(&png), "--skin", "missing"]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("no skin `missing`"));
}

#[test]
fn fixture_state_draws_the_skin_states_and_refuses_the_rest() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let png = dir.path().join("out.png");
    let png = text(&png);
    for state in ["empty", "signed-out", "long"] {
        let run = gui(&["--render-png", png, "--fixture-state", state]);
        assert!(run.status.success(), "{state}: {run:?}");
    }
    let run = gui(&[
        "--render-png",
        png,
        "--fixture-state",
        "long",
        "--fixture-games",
        "3",
    ]);
    assert!(run.status.success(), "{run:?}");

    for (args, said) in [
        (
            &["--fixture-state", "empty"][..],
            "needs --fixture or --render-png",
        ),
        (
            &[
                "--render-png",
                png,
                "--fixture-state",
                "empty",
                "--fixture-games",
                "3",
            ],
            "sizes only the `long` state",
        ),
        (
            &["--render-png", png, "--fixture-state", "loading"],
            "the window's own",
        ),
        (
            &["--render-png", png, "--fixture-state", "error"],
            "the window's own",
        ),
        (&["--render-png", png, "--fixture-state", "busy"], "busy"),
    ] {
        let run = gui(args);
        assert_eq!(run.status.code(), Some(2), "{args:?}: {run:?}");
        let stderr = String::from_utf8_lossy(&run.stderr);
        assert!(stderr.contains(said), "{args:?}: {stderr}");
    }
}

#[test]
fn skins_are_imported_and_listed_without_a_window() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let home = dir.path().join("home");
    let at_home = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_gogo-gui"))
            .args(args)
            .env("GOGO_HOME", &home)
            .output()
            .expect("gogo-gui runs")
    };
    let source = skin(&dir.path().join("source"), None);
    let manifest = source.join("skin.kdl");
    let renamed = std::fs::read_to_string(&manifest)
        .expect("the manifest")
        .replace("skin \"default\"", "skin \"mine\"");
    std::fs::write(&manifest, renamed).expect("a write");

    let run = at_home(&["--import-skin", text(&source)]);
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stdout).contains("installed mine 0.1.0"));
    assert!(home.join("skins/mine/skin.kdl").is_file());

    let run = at_home(&["--import-skin", text(&source)]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("--replace"));
    let run = at_home(&["--import-skin", text(&source), "--replace"]);
    assert_eq!(run.status.code(), Some(0), "{run:?}");

    let run = at_home(&["--list-skins"]);
    assert_eq!(installed_lines(&run), ["mine\t0.1.0\tDefault"], "{run:?}");

    let run = at_home(&[
        "--render-png",
        text(&dir.path().join("out.png")),
        "--skin",
        "mine",
    ]);
    assert!(run.status.success(), "{run:?}");

    // A title can't reorder or hide the listing's text.
    let titled = std::fs::read_to_string(&manifest)
        .expect("the manifest")
        .replace("\"Default\"", "\"Good\\u{202e}skin\"");
    std::fs::write(&manifest, titled).expect("a write");
    let run = at_home(&["--import-skin", text(&source), "--replace"]);
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    let run = at_home(&["--list-skins"]);
    assert_eq!(installed_lines(&run), ["mine\t0.1.0\tGood skin"], "{run:?}");

    std::fs::write(source.join("README.md"), "hello").expect("a write");
    let run = at_home(&["--import-skin", text(&source), "--replace"]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("README.md"));

    // Fictional data has no skin folder of its own.
    let run = gui(&["--fixture", "--list-skins"]);
    assert_eq!(run.status.code(), Some(2), "{run:?}");
}

#[test]
fn check_skin_exit_codes() {
    let dir = tempfile::tempdir().expect("a temporary folder");
    let good = skin(&dir.path().join("good"), None);
    let run = gui(&["--check-skin", text(&good)]);
    assert_eq!(run.status.code(), Some(0), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stdout).contains("0 errors"));

    let route = skin(
        &dir.path().join("route"),
        Some(("routes/game.kdl", "\nnonsense {")),
    );
    let run = gui(&["--check-skin", text(&route)]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
    assert!(String::from_utf8_lossy(&run.stderr).contains("routes/game.kdl"));

    let run = gui(&["--check-skin", text(&dir.path().join("missing"))]);
    assert_eq!(run.status.code(), Some(1), "{run:?}");
}

#[test]
fn usage_errors_exit_2() {
    // Never without arguments: that opens a window over the real account.
    for args in [
        &["--route", "game"][..],
        &["--render-png", "a.png", "--scale", "9"],
        &["--check-skin", "a", "--render-png", "b"],
        &["--unknown"],
        &["--skin", "a", "--dev", "b"],
        &["--replace"],
        &["--import-skin", "a", "--list-skins"],
    ] {
        let run = gui(args);
        assert_eq!(run.status.code(), Some(2), "{args:?}: {run:?}");
    }
}
