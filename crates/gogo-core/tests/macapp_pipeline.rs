//! Integration: full `mac-app` pipeline against a **fake Wine runtime**
//! (docs/design/10 §7) — a shell script named `wine` that logs its argv and
//! simulates `--version` / `wineboot -u` / an Inno Setup silent install. No
//! network, no real Wine; asserts bundle layout, `launch.conf`, plist identity,
//! and installer argv exactness. macOS only (codesign skipped): mac-app is a
//! macOS feature, and the launcher calls macOS tools by absolute path.
#![cfg(target_os = "macos")]

use gogo::engine::events::ProgressEvent;
use gogo::macapp::bundle::CodesignPolicy;
use gogo::macapp::{self, MacAppOptions, RuntimeMode};

/// A compat file's `[platforms.<this os>]` table holding `body` (#166).
fn on_this_os(body: &str) -> String {
    let os = macapp::compat::Os::current().key();
    format!("[platforms.{os}]\n{body}")
}

/// Build a fake runtime whose `wine` logs every invocation to `log_path` and
/// simulates: `--version` → `wine-9.0-fake`; `wineboot -u` → ok; a `*.exe`
/// argument → lay down a GOG-style install (`goggame-1.info` + `game.exe`)
/// under the `/DIR=` target derived from the installer argv.
fn fake_runtime(root: &std::path::Path, log_path: &std::path::Path) {
    let script = format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> "{log}"
printf 'ENV:%s\n' "$WINEPREFIX" >> "{log}"
printf 'CWD:%s\n' "$(pwd)" >> "{log}"
if [ "$1" = "--version" ]; then echo "wine-9.0-fake"; exit 0; fi
# The environment, to compare the game's with the close request's: all of it but
# WINEDLLOVERRIDES as a checksum, and that one as it is.
env_sum() {{ printf '%s ' "$(env | grep -v -E '^(_|SHLVL|WINEDLLOVERRIDES)=' | sort | cksum)"; env | grep '^WINEDLLOVERRIDES=' || echo unset; }}
# #220: the launcher asks the game to close. FAKE_CLOSE=works: it does; =hang:
# the request itself never returns; =slow: works after 2 s; else the game ignores it.
if [ "$*" = "wineboot --end-session" ]; then
  printf 'CLOSEENV:%s %s\n' "$0" "$(env_sum)" >> "{log}"
  case "${{FAKE_CLOSE:-}}" in
    works|slow)
      if [ "$FAKE_CLOSE" = slow ]; then echo $$ > "$FAKE_WINESERVER.asker"; sleep 2; fi
      kill -KILL -- "-$(cat "$FAKE_WINE_HANG.group")" "$(cat "$FAKE_WINESERVER.pid")";;
    hang) trap '' TERM; echo $$ > "$FAKE_WINESERVER.asker"; exec sleep 300;;
  esac
  exit 0
fi
if [ "$1" = "wineboot" ]; then
  mkdir -p "$WINEPREFIX/drive_c" "$WINEPREFIX/dosdevices"
  ln -sfn ../drive_c "$WINEPREFIX/dosdevices/c:"
  ln -sfn / "$WINEPREFIX/dosdevices/z:"
  # What real Wine adds (#55): home links into the builder's $HOME and a
  # drive letter per mounted volume.
  mkdir -p "$WINEPREFIX/drive_c/users/${{USER:-u}}/AppData/Roaming"
  ln -sfn "$HOME/Documents" "$WINEPREFIX/drive_c/users/${{USER:-u}}/Documents"
  ln -sfn "$HOME/Templates" "$WINEPREFIX/drive_c/users/${{USER:-u}}/AppData/Roaming/Templates"
  ln -sfn /Volumes/Other "$WINEPREFIX/dosdevices/d:"
  exit 0
fi
# Inno's /LOG=Z:\path (#56): write a log where gogo asked for it.
INNO_LOG=""
for a in "$@"; do
  case "$a" in /LOG=Z:*) INNO_LOG=$(printf '%s' "${{a#/LOG=Z:}}" | tr '\\' '/');; esac
done
[ -n "$INNO_LOG" ] && printf 'Log opened.\nSetup version: Inno Setup 5.6.1 (u)\n' > "$INNO_LOG"
case "$1" in
  *fail_support.exe) exit 1;;
  *fail_inno.exe)
    printf 'Creating directory: C:\\GOG\\x\nException message:\nFake failure in the [Code] section.\n' >> "$INNO_LOG"
    echo "fake inno stderr" >&2
    exit 1;;
  # A v2 launcher run (a Windows path). FAKE_WINE_HANG=<pidfile>: hang, with
  # a TERM-ignoring child in the game's process group (#42 teardown test).
  C:*)
    printf 'DLLOV:%s\n' "${{WINEDLLOVERRIDES:-}}" >> "{log}"
    [ -z "${{GOGO_LAUNCHER_STARTED:-}}" ] || echo "the mark's path leaked" >> "{log}"
    env | grep -E '^(VK|MVK)_' | sort | sed 's/^/VKENV:/' >> "{log}"
    [ -z "${{FAKE_ENV:-}}" ] || env | sed 's/^/ALL:/' >> "{log}"
    printf 'VARS:%s\n' "$(env | sed -n -e '/^DYLD_/{{p;d;}}' -e 's/^\([A-Za-z_][A-Za-z0-9_]*\)=.*/\1/p' | sort | tr '\n' ' ')" >> "{log}"
    printf 'GAMEENV:%s %s\n' "$0" "$(env_sum)" >> "{log}"
    # FAKE_WINESERVER=<a binary of that name>: runs as this prefix's server, in
    # a process group and a directory of its own as Wine's does (#220).
    if [ -n "${{FAKE_WINESERVER:-}}" ]; then
      SRV="$(dirname "$FAKE_WINESERVER")/.wine-$(id -u)/server-$(printf '%x-%x' $(/usr/bin/stat -f '%d %i' "$WINEPREFIX"))"
      mkdir -p "$SRV"
      set -m
      (cd "$SRV" && exec "$FAKE_WINESERVER" 300) </dev/null >/dev/null 2>&1 &
      echo $! > "$FAKE_WINESERVER.pid"
      set +m
      echo $$ > "$FAKE_WINE_HANG.group"
    fi
    if [ -n "${{FAKE_WINE_HANG:-}}" ]; then
      (trap '' TERM; exec sleep 300) &
      # Renamed into place: the test reads it as soon as it exists.
      echo $! > "$FAKE_WINE_HANG.tmp" && mv "$FAKE_WINE_HANG.tmp" "$FAKE_WINE_HANG"
      # A launcher exe: the game goes on without it.
      [ -z "${{FAKE_WINE_LEAVES:-}}" ] || exit 0
      sleep 300
    fi
    # FAKE_WINE_EXIT=<n>: chatter on both streams, then exit n (#77 run log).
    if [ -n "${{FAKE_WINE_EXIT:-}}" ]; then
      sleep "${{FAKE_WINE_SLEEP:-0}}"
      echo "fake-wine stdout line"
      echo "fake-wine stderr line" >&2
      exit "$FAKE_WINE_EXIT"
    fi
    exit 0;;
esac
case "$1" in
  *.exe)
    TARGET=""
    for a in "$@"; do
      case "$a" in /DIR=*) TARGET="${{a#/DIR=}}";; esac
    done
    # "C:\GOG\test-game" → "$WINEPREFIX/drive_c/GOG/test-game"
    REL=$(printf '%s' "$TARGET" | sed 's|^C:\\||; s|\\|/|g')
    DIR="$WINEPREFIX/drive_c/$REL"
    mkdir -p "$DIR"
    # Only seed the goggame info when the target has none: a depot-lane clone
    # already carries the real one, and a second info would hijack entry
    # discovery nondeterministically (dir-walk order; live CI finding).
    ls "$DIR"/goggame-*.info >/dev/null 2>&1 || printf '%s' '{{"name":"Test Game","playTasks":[{{"type":"FileTask","category":"game","path":"game.exe","isPrimary":true}}]}}' > "$DIR/goggame-1.info"
    printf 'MZ' > "$DIR/game.exe"
    # What GOG's support installer writes into the game's folder (#1220).
    case "$1" in *galaxy_*) [ -z "${{FAKE_SUPPORT:-}}" ] || (cd "$DIR" && eval "$FAKE_SUPPORT");; esac
    echo "fake inno stderr" >&2
    ;;
esac
exit 0
"#,
        log = log_path.display()
    );
    let bin = root.join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(bin.join("wine"), script).unwrap();
    // wineserver: logs, terminates on -k, reports "not running" on -p.
    let ws = format!(
        r#"#!/bin/sh
echo "wineserver $*" >> "{log}"
if [ -n "${{FAKE_WINESERVER:-}}" ]; then
  if [ "$1" = "-k" ]; then kill -KILL "$(cat "$FAKE_WINESERVER.pid")"; fi
  if [ "$1" = "-w" ]; then while kill -0 "$(cat "$FAKE_WINESERVER.pid")"; do sleep 0.1; done 2>/dev/null; fi
fi
if [ "$1" = "-k" ]; then exit 0; fi
if [ "$1" = "-p" ]; then exit 3; fi
exit 0
"#,
        log = log_path.display()
    );
    std::fs::write(bin.join("wineserver"), ws).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(
            bin.join("wineserver"),
            std::fs::Permissions::from_mode(0o755),
        )
        .unwrap();
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(bin.join("wine"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

#[test]
fn full_pipeline_with_fake_runtime() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);

    // A standalone "installer": only used as an argv token by the fake wine.
    let installers = tmp.path().join("installers");
    std::fs::create_dir_all(&installers).unwrap();
    let installer = installers.join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ fake").unwrap();
    std::fs::write(installers.join("setup_testgame_1.0-1.bin"), b"part").unwrap();

    let out = tmp.path().join("out");
    let opts = MacAppOptions {
        installer: Some(installer.clone()),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir.clone()),
        out_dir: out.clone(),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut emit = move |ev: &ProgressEvent| {
        sink.lock().unwrap().push(match ev {
            ProgressEvent::RuntimeResolved { .. } => "RuntimeResolved".to_string(),
            ProgressEvent::PrefixStaged => "PrefixStaged".to_string(),
            ProgressEvent::InstallStarted => "InstallStarted".to_string(),
            ProgressEvent::InstallFinished { .. } => "InstallFinished".to_string(),
            ProgressEvent::BundleAssembled => "BundleAssembled".to_string(),
            ProgressEvent::Codesigned => "Codesigned".to_string(),
            _ => "other".to_string(),
        });
    };

    let plan = macapp::plan(&opts, None, &mut emit).expect("plan");
    assert_eq!(plan.display, "Test Game");
    assert_eq!(plan.slug, "test-game");
    assert_eq!(plan.runtime.version, "wine-9.0-fake");
    assert_eq!(plan.installer.as_ref().unwrap().bin_parts.len(), 1);

    let bytes = macapp::execute(&plan, CodesignPolicy::Skip, &mut emit).expect("execute");
    assert!(bytes > 0);

    // Bundle layout (design 10 §2.5–2.7; portable, #84).
    let bundle = out.join("Test Game.app");
    assert!(bundle.join("Contents/MacOS/Test Game").is_file());
    assert!(bundle.join("Contents/Info.plist").is_file());
    assert!(bundle.join("Contents/Resources/launch.conf").is_file());
    assert!(bundle.join("Contents/Resources/gogo-launch.toml").is_file());
    assert!(bundle.join("Contents/Resources/wine/bin/wine").is_file());
    assert!(bundle.join("Contents/Resources/LICENSE-wine.txt").is_file());
    assert!(!bundle.join("Contents/Resources/README-GPTK.txt").exists());

    // Plist identity: slug in the identifier, display name in Executable.
    let plist = std::fs::read_to_string(bundle.join("Contents/Info.plist")).unwrap();
    assert!(plist.contains("<string>com.noosxe.gogo.test-game</string>"));
    assert!(plist.contains("<key>CFBundleExecutable</key>"));
    assert!(plist.contains("<string>Test Game</string>"));

    // launch.conf points inside the bundle (wine binary + game tree), and
    // the exe is the installed game's Windows path.
    let conf = std::fs::read_to_string(bundle.join("Contents/Resources/launch.conf")).unwrap();
    assert!(conf.contains("WINE='wine/bin/wine'"), "{conf}");
    assert!(conf.contains("GAME_SRC='game/test-game'"), "{conf}");
    assert!(conf.contains(r"EXE='C:\GOG\test-game\game.exe'"), "{conf}");

    // Installer argv exactness (design 10 §2.3): wineboot first, then the
    // silent Inno Setup invocation with the deterministic Windows target.
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(logged.contains("wineboot -u"), "{logged}");
    assert!(logged.contains("wineserver -k"), "{logged}");
    assert!(
        logged.contains(&installer.display().to_string()),
        "{logged}"
    );
    assert!(logged.contains("/VERYSILENT"), "{logged}");
    assert!(logged.contains("/SUPPRESSMSGBOXES"), "{logged}");
    assert!(logged.contains("/NORESTART"), "{logged}");
    assert!(logged.contains(r"/DIR=C:\GOG\test-game"), "{logged}");
    assert!(logged.contains("/SP-"), "{logged}");
    assert!(logged.contains(r"\install\inno.log"), "{logged}");

    // The game the fake installer laid down is in the bundle; no prefix is,
    // and the staging dir it was installed into is gone.
    assert!(
        bundle
            .join("Contents/Resources/game/test-game/game.exe")
            .is_file()
    );
    assert!(!bundle.join("Contents/Resources/prefix").exists());
    let left: Vec<_> = std::fs::read_dir(&out)
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from("Test Game.app")]);

    // Event sequence (design 10 §6).
    let seen = events.lock().unwrap();
    let expected = [
        "RuntimeResolved",
        "PrefixStaged",
        "InstallStarted",
        "InstallFinished",
        "BundleAssembled",
        "Codesigned",
    ];
    for tag in expected {
        assert!(seen.iter().any(|t| t == tag), "missing {tag} in {seen:?}");
    }
}

#[test]
fn execute_refuses_to_clobber_existing_bundle() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    // Pre-create the bundle root: execute must refuse.
    std::fs::create_dir_all(&plan.bundle.root).unwrap();
    let err = macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap_err();
    assert!(matches!(
        err,
        gogo::macapp::MacAppError::BundleExists { .. }
    ));

    // Without overwrite too, for one that was there when planning.
    let opts2 = MacAppOptions {
        overwrite: false,
        ..opts
    };
    let mut plan = macapp::plan(&opts2, None, &mut |_| {}).expect("plan");
    assert!(plan.replaces);
    plan.replace_any = true;
    let err = macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap_err();
    assert!(matches!(
        err,
        gogo::macapp::MacAppError::BundleExists { .. }
    ));
}

/// Env-mutation lock for tests that set GOGO_HOME/WINETRICKS (integration
/// tests cannot reach the core crate's env mutex).
static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[test]
fn winetricks_verbs_run_with_wine_shims_and_notice() {
    // Design 12 §8 composition: a recipe winetricks verb runs through the
    // preference chain with WINE=<the build's wine>, the shim dir prepended to
    // PATH (child-scoped), and produces the bundle's LGPL notice.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let wt_log = tmp.path().join("winetricks.log");
    let wt = tmp.path().join("fake-winetricks");
    std::fs::write(
        &wt,
        format!(
            "#!/bin/sh\nprintf 'argv: %s\\nWINE=%s\\nPATH=%s\\n' \"$*\" \"$WINE\" \"$PATH\" >> \"{}\"\nexit 0\n",
            wt_log.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    // A recipe file whose only step is a winetricks verb (design 11 §3.1).
    let recipe = tmp.path().join("recipe.json");
    std::fs::write(
        &recipe,
        r#"{"files": [], "installer": [{"task": {"name": "winetricks", "app": "corefonts"}}]}"#,
    )
    .unwrap();

    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();
    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::File(recipe),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    // Sandbox the store (shims materialize under state_dir) + override the
    // winetricks resolution with our fake.
    // SAFETY: env mutation under ENV_LOCK; no other test in this binary
    // reads GOGO_HOME/WINETRICKS concurrently.
    unsafe {
        std::env::set_var("GOGO_HOME", tmp.path().join("home"));
        std::env::set_var("WINETRICKS", &wt);
    }
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");
    // SAFETY: restore.
    unsafe {
        std::env::remove_var("WINETRICKS");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);

    let logged = std::fs::read_to_string(&wt_log).expect("fake winetricks ran");
    assert!(logged.contains("argv: -q corefonts"), "{logged}");
    assert!(
        logged.contains("WINE=") && logged.contains("runtime/bin/wine"),
        "WINE must be the build's wine: {logged}"
    );
    assert!(
        logged.contains("tools/shims"),
        "shim dir must be PATH-prepended: {logged}"
    );
    // The LGPL notice lands in the bundle (design 12 §8).
    let bundle = tmp.path().join("Test Game.app");
    assert!(
        bundle
            .join("Contents/Resources/LICENSE-winetricks.txt")
            .is_file()
    );
}

#[test]
fn recipe_wine_pin_recommends_cached_catalog_runtime() {
    // Design 12 §6-§7: a recipe's wine pin (D6 advisory) drives the auto
    // runtime ladder to the recommendation; a cached store entry satisfies
    // it without brew or network.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    // A fake installer + runtime for the pipeline inputs.
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    // A cached winecx26 store entry (the default track) (manifest + probeable tree in design 16's
    // `{engine,Frameworks}` layout).
    let home = tmp.path().join("home");
    let tree = home.join("runtimes/winecx26/26.3-20261014/engine/bin");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::create_dir_all(home.join("runtimes/winecx26/26.3-20261014/Frameworks")).unwrap();
    std::fs::write(tree.join("wine"), "#!/bin/sh\necho 'wine-11.0'\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(tree.join("wine"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    std::fs::write(
        home.join("runtimes/manifest.json"),
        r#"[{"id":"winecx26","version":"26.3-20261014","sha256":"0","fetched_at":"2026-01-01T00:00:00Z","upstream_url":"x","entry_rel":"engine/bin/wine","bytes":16}]"#,
    )
    .unwrap();

    // The recipe fixture with a Linux wine pin (design 11 §8 shape).
    let recipe = tmp.path().join("recipe.json");
    std::fs::write(
        &recipe,
        r#"{"files": [], "installer": [], "wine": {"version": "lutris-7.2-2"}}"#,
    )
    .unwrap();

    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Auto,
        runtime_path: None,
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::File(recipe),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    let mut warns: Vec<String> = Vec::new();
    // SAFETY: env mutation under ENV_LOCK (established pattern above).
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
    }
    let plan = macapp::plan(&opts, None, &mut |ev| {
        if let ProgressEvent::Warn { message } = ev {
            warns.push(message.clone());
        }
    })
    .expect("plan");
    // SAFETY: restore.
    unsafe {
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);

    let sel = plan.recipe.as_ref().expect("recipe selected at plan time");
    assert_eq!(sel.wine_version.as_deref(), Some("lutris-7.2-2"));
    assert!(!sel.from_search, "file recipes are pinned, not searched");
    // The ladder: recommendation (the default track, winecx26) satisfied from
    // the store cache.
    assert_eq!(plan.runtime.version, "wine-11.0");
    assert_eq!(plan.runtime.mode, RuntimeMode::Catalog("winecx26".into()));
    assert_eq!(
        macapp::launch::frameworks_of(&plan.runtime),
        Some(home.join("runtimes/winecx26/26.3-20261014/Frameworks"))
    );
    assert_eq!(plan.runtime_downloaded, None);
    assert!(
        warns
            .iter()
            .any(|w| w.contains("recipe wine pin") && w.contains("Linux")),
        "advisory notice missing: {warns:?}"
    );
}

#[test]
fn auto_recipe_discovery_and_gogid_crosscheck() {
    // Design 12 §6: auto discovery at plan time (search by display name),
    // then the authoritative gogid cross-check post-install — a mismatching
    // pre-selected script downgrades to RecipeMiss + recipe-less continuation.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    // One runtime keeps the wiremock server alive across plan+execute.
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let server = rt.block_on(async {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};
        let server = wiremock::MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/games"))
            .and(query_param("search", "Test Game"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "id": 1, "slug": "test-game", "name": "Test Game",
                    "provider_games": [{"slug": "1", "service": "gog"}]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/games/test-game"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<a href="/api/installers/test-game-gog?format=json">Download script</a>"#,
            ))
            .mount(&server)
            .await;
        // gogid 999 mismatches the installed game's goggame-1.info (id 1).
        Mock::given(method("GET"))
            .and(path("/api/installers/test-game-gog"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "slug": "test-game-gog", "game_slug": "test-game",
                    "name": "Test Game", "version": "1.0", "runner": "wine",
                    "user": "alice", "updated_at": "2026-01-01", "gogid": 999,
                    "script": {
                        "files": [],
                        "installer": [],
                        "game": {"exe": "drive_c/GOG/test-game/other.exe"}
                    }
                }]
            })))
            .mount(&server)
            .await;
        server
    });

    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::Auto,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: Some(server.uri()),
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    let mut tags: Vec<&'static str> = Vec::new();
    let mut miss_keys: Vec<String> = Vec::new();
    let mut record = |ev: &ProgressEvent| match ev {
        ProgressEvent::RecipeResolved { .. } => tags.push("RecipeResolved"),
        ProgressEvent::RecipeMiss { key } => miss_keys.push(key.clone()),
        _ => {}
    };
    let plan = macapp::plan(&opts, None, &mut record).expect("plan");
    let sel = plan
        .recipe
        .as_ref()
        .expect("auto discovery selected a script");
    assert!(sel.from_search);
    assert_eq!(sel.installer.slug, "test-game-gog");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut record).expect("execute");
    drop(record);
    assert!(
        tags.contains(&"RecipeResolved"),
        "plan-time resolution: {tags:?}"
    );
    assert!(
        miss_keys
            .iter()
            .any(|k| k.contains("999") && k.contains("1")),
        "gogid mismatch must downgrade: {miss_keys:?}"
    );
    // Recipe-less continuation: the default entry point, not the recipe's exe.
    let conf = std::fs::read_to_string(
        tmp.path()
            .join("Test Game.app/Contents/Resources/launch.conf"),
    )
    .unwrap();
    assert!(conf.contains("game.exe"), "{conf}");
    assert!(!conf.contains("other.exe"), "{conf}");
    drop(guard);
}

/// #125: an installed Homebrew wine (on a GPTK-cask Mac, a link into Game
/// Porting Toolkit.app) is a menu lane, never the ladder's pick: with nothing
/// cached the menu preselects the default track's download.
#[test]
fn auto_ladder_never_picks_a_host_brew_wine() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();
    // `brew --prefix` → <tmp>/brew, whose bin/wine64 is a working fake wine.
    let brew_prefix = tmp.path().join("brew");
    fake_runtime(&brew_prefix, &tmp.path().join("wine.log"));
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::write(
        bin.join("brew"),
        format!("#!/bin/sh\necho '{}'\n", brew_prefix.display()),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(bin.join("brew"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let home = tmp.path().join("home"); // empty runtime store

    let seen: std::sync::Arc<std::sync::Mutex<Vec<gogo::macapp::PromptSpec>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    // Cancel the menu: only what it offered and preselected matters.
    let prompter: std::sync::Arc<gogo::macapp::PromptFn> =
        std::sync::Arc::new(move |spec: &gogo::macapp::PromptSpec| {
            seen2.lock().unwrap().push(spec.clone());
            None
        });
    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Auto,
        runtime_path: None,
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::None,
        runtime_menu: true,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let old_path = std::env::var("PATH").unwrap_or_default();
    // SAFETY: env mutation under ENV_LOCK (established pattern above).
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("PATH", format!("{}:/usr/bin:/bin", bin.display()));
    }
    let res = macapp::plan(&opts, Some(prompter.as_ref()), &mut |_| {});
    // SAFETY: restore.
    unsafe {
        std::env::set_var("PATH", &old_path);
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);

    assert!(res.is_err(), "the menu was cancelled");
    let specs = seen.lock().unwrap();
    let menu = specs
        .iter()
        .find(|sp| matches!(sp.kind, gogo::macapp::PromptKind::Select))
        .expect("menu prompted");
    assert!(
        menu.items
            .iter()
            .any(|i| i.starts_with("brew ") && i.contains("(installed)")),
        "the host brew wine is still a lane: {:?}",
        menu.items
    );
    let pick = &menu.items[menu.default];
    assert!(
        pick.starts_with("download winecx"),
        "default track preselected, not brew: {pick:?} in {:?}",
        menu.items
    );
}

#[test]
fn runtime_menu_offers_cached_and_custom_path_lanes() {
    // §5/§9: with nothing auto-resolvable (no cached ladder hit, no brew on
    // the scrubbed PATH), the injected renderer gets the runtime menu; a
    // cached pick resolves from the store, and the custom-path lane
    // re-prompts on invalid input then accepts a valid tree.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    // A cached wine-devel store entry.
    let home = tmp.path().join("home");
    let tree = home.join("runtimes/wine-devel/1.2/bin");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(tree.join("wine"), "#!/bin/sh\necho wine-1.2-devel\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(tree.join("wine"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    std::fs::write(
        home.join("runtimes/manifest.json"),
        r#"[{"id":"wine-devel","version":"1.2","sha256":"0","fetched_at":"2026-01-01T00:00:00Z","upstream_url":"x","entry_rel":"bin/wine","bytes":16}]"#,
    )
    .unwrap();

    // Answers: first the menu → custom… path (invalid), then the Input
    // re-prompt → the valid fake runtime dir. Asserts the re-prompt loop.
    let valid = runtime_dir.clone();
    let seen: std::sync::Arc<std::sync::Mutex<Vec<gogo::macapp::PromptSpec>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let prompter: std::sync::Arc<gogo::macapp::PromptFn> =
        std::sync::Arc::new(move |spec: &gogo::macapp::PromptSpec| {
            seen2.lock().unwrap().push(spec.clone());
            match spec.kind {
                gogo::macapp::PromptKind::Select => Some(gogo::macapp::PromptAnswer::Other(
                    "/nonexistent-runtime".into(),
                )),
                gogo::macapp::PromptKind::Input => Some(gogo::macapp::PromptAnswer::Other(
                    valid.display().to_string(),
                )),
                gogo::macapp::PromptKind::Confirm { .. } => {
                    Some(gogo::macapp::PromptAnswer::Confirmed(false))
                }
                _ => None,
            }
        });

    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Auto,
        runtime_path: None,
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::None,
        runtime_menu: true,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    let old_path = std::env::var("PATH").unwrap_or_default();
    // SAFETY: env mutation under ENV_LOCK (established pattern above).
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("PATH", "/usr/bin:/bin"); // hide brew → ladder reaches the menu
    }
    let plan = macapp::plan(&opts, Some(prompter.as_ref()), &mut |_| {}).expect("plan");
    // SAFETY: restore.
    unsafe {
        std::env::set_var("PATH", &old_path);
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);

    // The custom-path lane won after one re-prompt. probe() canonicalizes
    // the binary (/tmp → /private/tmp on macOS), so compare canonical forms.
    assert_eq!(plan.runtime.mode, RuntimeMode::Path);
    let canon = runtime_dir.canonicalize().unwrap();
    assert!(
        plan.runtime.wine.starts_with(&canon),
        "{} !~ {}",
        plan.runtime.wine.display(),
        canon.display()
    );
    let specs = seen.lock().unwrap();
    let menu = specs
        .iter()
        .find(|sp| matches!(sp.kind, gogo::macapp::PromptKind::Select))
        .expect("menu prompted");
    assert!(menu.allow_other, "custom-path entry offered");
    assert!(!menu.allow_none);
    assert!(
        menu.items
            .iter()
            .any(|i| i.contains("wine-devel 1.2 (✓ cached)")),
        "cached flavors lead the menu: {:?}",
        menu.items
    );
    assert!(
        menu.items
            .iter()
            .any(|i| i.starts_with("download wine-staging")),
        "downloadable flavors offered: {:?}",
        menu.items
    );
    assert!(
        menu.items
            .iter()
            .any(|i| i.starts_with("download winecx") && i.contains("recommended")),
        "the default track (winecx) is marked recommended"
    );
    let reprompt = specs
        .iter()
        .find(|sp| matches!(sp.kind, gogo::macapp::PromptKind::Input))
        .expect("re-prompt");
    assert!(
        reprompt.title.contains("invalid runtime path"),
        "{}",
        reprompt.title
    );
}

#[test]
fn recipe_picker_index_and_free_text_lanes() {
    // §9: >1 ranked candidates → the FuzzySelect picker; Index picks the
    // candidate; free text resolves as a local script path (slug-first rule
    // covered by the unit tests of choose_recipe's resolution helper).
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let recipe_file = tmp.path().join("pinned.json");
    std::fs::write(
        &recipe_file,
        r#"{"files": [], "installer": [], "wine": {"version": "wine-stable"}}"#,
    )
    .unwrap();

    let path_answer = recipe_file.display().to_string();
    let prompter: std::sync::Arc<gogo::macapp::PromptFn> =
        std::sync::Arc::new(move |spec: &gogo::macapp::PromptSpec| match spec.kind {
            gogo::macapp::PromptKind::Fuzzy => {
                assert!(spec.allow_other && spec.allow_none);
                Some(gogo::macapp::PromptAnswer::Other(path_answer.clone()))
            }
            // The ddraw Confirm follows the picker (design 13 D1); decline.
            gogo::macapp::PromptKind::Confirm { .. } => {
                Some(gogo::macapp::PromptAnswer::Confirmed(false))
            }
            _ => None,
        });

    // Wiremock Lutris with two installers (newer first after ranking).
    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let server = rt.block_on(async {
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, ResponseTemplate};
        let server = wiremock::MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/games"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "id": 1, "slug": "test-game", "name": "Test Game",
                    "provider_games": [{"slug": "1", "service": "gog"}]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/games/test-game"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<a href="/api/installers/gog-a?format=json">Download script</a>
                   <a href="/api/installers/gog-b?format=json">Download script</a>"#,
            ))
            .mount(&server)
            .await;
        for (slug, updated) in [("gog-a", "2026-01-02"), ("gog-b", "2026-01-01")] {
            Mock::given(method("GET"))
                .and(path(format!("/api/installers/{slug}")))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "count": 1,
                    "results": [{
                        "slug": slug, "game_slug": "test-game", "name": "Test Game",
                        "version": "1.0", "runner": "wine", "user": "alice",
                        "updated_at": updated, "gogid": 1,
                        "script": {"files": [], "installer": []}
                    }]
                })))
                .mount(&server)
                .await;
        }
        server
    });

    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::Auto,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: Some(server.uri()),
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let plan = macapp::plan(&opts, Some(prompter.as_ref()), &mut |_| {}).expect("plan");
    drop(guard);

    // Free text resolved as the local script path → pinned file semantics.
    let sel = plan.recipe.as_ref().expect("recipe selected");
    assert_eq!(sel.installer.slug, "pinned");
    assert_eq!(sel.installer.version, "local file");
    assert!(!sel.from_search, "free-text file picks are pinned");
    assert_eq!(sel.wine_version.as_deref(), Some("wine-stable"));
}

#[test]
fn recipes_list_and_show_inspection_path() {
    // Design 11 §1/§3 (design 12 §12 phase 5): recipe_candidates ranks the
    // corpus for a game name; recipe_by_slug fetches one record; the
    // inspection ctx + interpret::plan classify it without touching the
    // filesystem (nominal paths — classification is pure).
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());

    let script = serde_json::json!({
        "wine": {"version": "lutris-ge-proton9-20"},
        "files": [
            {"gog": "N/A:Select the GOG offline installer"},
            {"patch": "https://example.com/patch.zip"}
        ],
        "installer": [
            {"task": {"name": "wineexec", "executable": "gog", "args": "/NOGUI /SUPPRESSMSGBOXES"}},
            {"task": {"name": "winetricks", "app": ["corefonts", "ddraw"]}},
            {"execute": {"file": "patch", "args": "/q"}}
        ]
    });

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let server = rt.block_on(async {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};
        let server = wiremock::MockServer::start().await;
        Mock::given(method("GET"))
            .and(path("/api/games"))
            .and(query_param("search", "Test Game"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "id": 1, "slug": "test-game", "name": "Test Game",
                    "provider_games": [{"slug": "1", "service": "gog"}]
                }]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/games/test-game"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<a href="/api/installers/gog-a?format=json">Download script</a>"#,
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/installers/gog-a"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "slug": "gog-a", "game_slug": "test-game", "name": "Test Game",
                    "version": "1.0", "runner": "wine", "user": "alice",
                    "updated_at": "2026-01-02", "gogid": 1,
                    "script": script
                }]
            })))
            .mount(&server)
            .await;
        // A second, stale installer proves ranking (newer first).
        Mock::given(method("GET"))
            .and(path("/games/older-game"))
            .respond_with(ResponseTemplate::new(200).set_body_string(""))
            .mount(&server)
            .await;
        server
    });

    // list: ranked candidates for the game name (recipes list).
    let candidates =
        macapp::recipe_candidates(Some(&server.uri()), "Test Game").expect("candidates");
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].slug, "gog-a");
    assert_eq!(candidates[0].runner, "wine");

    // show: fetch by slug, classify with the inspection ctx.
    let inst = macapp::recipe_by_slug(Some(&server.uri()), "gog-a").expect("record");
    assert_eq!(inst.slug, "gog-a");
    let pin = gogo::macapp::lutris::wine_version(&inst.script);
    assert_eq!(pin.as_deref(), Some("lutris-ge-proton9-20"));
    let rec = gogo::macapp::catalog::recommend_for_wine(pin.as_deref());
    assert_eq!(rec.id, gogo::macapp::catalog::DEFAULT_RUNTIME);
    assert!(rec.notice.is_some(), "Linux-only pin carries the notice");

    let ctx = macapp::inspection_ctx(&inst.script);
    let plan = gogo::macapp::interpret::plan(&inst.script, &ctx);
    use gogo::macapp::interpret::Step;
    assert!(plan.steps.iter().any(|(i, s)| {
        matches!(s, Step::HarvestInstallerArgs { args } if args.contains("/NOGUI") && *i == 0)
    }));
    assert!(
        plan.steps.iter().any(
            |(_, s)| matches!(s, Step::Winetricks { verbs } if verbs == &["corefonts", "ddraw"])
        )
    );
    assert!(
        plan.skipped
            .iter()
            .any(|s| s.verb == "execute" && s.reason.to_lowercase().contains("shell"))
    );
    assert!(plan.installer_args.iter().any(|a| a == "/NOGUI"));
    drop(guard);
}

#[test]
fn recipe_discovery_trims_version_and_falls_back_to_shorter_queries() {
    // Live-verified shapes (2026-10-19): "Pharaoh gold 2 1 0 15" must first
    // lose the GOG version tail (display_name), then the strict Lutris search
    // must fall back "Pharaoh gold" → "Pharaoh", and pick_game must land on
    // the token-overlapping GOG-linked game — not the alphabetically-first
    // loose match.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let display = macapp::display_name(
        std::path::Path::new("/x/setup_pharaoh_gold_2.1.0.15.exe"),
        None,
    );
    assert_eq!(display, "Pharaoh gold");

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let server = rt.block_on(async {
        use wiremock::matchers::{method, path, query_param};
        use wiremock::{Mock, ResponseTemplate};
        let server = wiremock::MockServer::start().await;
        // Strict search: the full name answers nothing…
        Mock::given(method("GET"))
            .and(path("/api/games"))
            .and(query_param("search", "Pharaoh gold"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 0, "results": []
            })))
            .mount(&server)
            .await;
        // …the trimmed name answers the loose 20-match page (subset here).
        Mock::given(method("GET"))
            .and(path("/api/games"))
            .and(query_param("search", "Pharaoh"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 20,
                "results": [
                    {"id": 1, "slug": "arizona-rose-and-the-pharaohs-riddles",
                     "name": "Arizona Rose and the Pharaohs' Riddles",
                     "provider_games": []},
                    {"id": 2, "slug": "pharaoh-a-new-era", "name": "Pharaoh: A New Era",
                     "provider_games": [{"slug": "1207659027", "service": "gog"}]},
                    {"id": 3, "slug": "pharaoh", "name": "Pharaoh",
                     "provider_games": [{"slug": "1207659017", "service": "gog"}]}
                ]
            })))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/games/pharaoh"))
            .respond_with(ResponseTemplate::new(200).set_body_string(
                r#"<a href="/api/installers/pharaoh-cd-cnc-ddraw?format=json">x</a>"#,
            ))
            .mount(&server)
            .await;
        Mock::given(method("GET"))
            .and(path("/api/installers/pharaoh-cd-cnc-ddraw"))
            .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                "count": 1,
                "results": [{
                    "slug": "pharaoh-cd-cnc-ddraw", "game_slug": "pharaoh",
                    "name": "Pharaoh", "version": "CD + cnc-ddraw", "runner": "wine",
                    "user": "legluondunet", "updated_at": "2024-06-01",
                    "gogid": 1207659017,
                    "script": {"files": [], "installer": []}
                }]
            })))
            .mount(&server)
            .await;
        server
    });

    let candidates = macapp::recipe_candidates(Some(&server.uri()), &display).unwrap();
    assert_eq!(candidates.len(), 1);
    assert_eq!(candidates[0].slug, "pharaoh-cd-cnc-ddraw");
    drop(guard);
}

#[test]
fn search_recipe_failure_degrades_pinned_stays_fatal() {
    // Design 11 §7 (amended): a recipe step escaping both the bundle and the
    // cache fails the phase. Search-discovered → loud warn + recipe-less
    // finalize (the bundle still gets a launcher + Info.plist); pinned → Err.
    // Regression shape of the live 2026-10-19 pharaoh incident, where the
    // same abort left a "damaged or incomplete" half-bundle behind.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let server =
        rt.block_on(async {
            use wiremock::matchers::{method, path, query_param};
            use wiremock::{Mock, ResponseTemplate};
            let server = wiremock::MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/games"))
                .and(query_param("search", "Test Game"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "count": 1,
                    "results": [{
                        "id": 1, "slug": "test-game", "name": "Test Game",
                        "provider_games": [{"slug": "1", "service": "gog"}]
                    }]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/games/test-game"))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    r#"<a href="/api/installers/test-game-gog?format=json">x</a>"#,
                ))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/installers/test-game-gog"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "count": 1,
                    "results": [{
                        "slug": "test-game-gog", "game_slug": "test-game",
                        "name": "Test Game", "version": "1.0", "runner": "wine",
                        "user": "alice", "updated_at": "2026-01-01", "gogid": 1,
                        "script": {
                            "files": [],
                            "installer": [
                                {"write_file": {"file": "$CACHE/../../escaped.txt",
                                                "content": "pwned"}}
                            ]
                        }
                    }]
                })))
                .mount(&server)
                .await;
            server
        });

    // Search-discovered (Auto): degrade to a complete, recipe-less bundle.
    let opts = MacAppOptions {
        installer: Some(installer.clone()),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir.clone()),
        out_dir: tmp.path().join("out-auto"),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::Auto,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: Some(server.uri()),
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let mut warns = Vec::new();
    let mut record = |ev: &ProgressEvent| {
        if let ProgressEvent::Warn { message } = ev {
            warns.push(message.clone());
        }
    };
    let plan = macapp::plan(&opts, None, &mut record).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut record).unwrap();
    let root = plan.bundle_path.clone();
    assert!(
        root.join("Contents/MacOS/Test Game").exists(),
        "no launcher"
    );
    assert!(root.join("Contents/Info.plist").exists(), "no Info.plist");
    assert!(
        warns
            .iter()
            .any(|w| w.contains("recipe test-game-gog failed")),
        "no degrade warn: {warns:?}"
    );
    assert!(
        !tmp.path().join("escaped.txt").exists(),
        "escaping write must not land"
    );

    // Pinned (--recipe <file>): the same failure is fatal (design 11 §7).
    let script = tmp.path().join("escape.yml");
    std::fs::write(
        &script,
        r#"{"files": [], "installer": [
            {"write_file": {"file": "$CACHE/../../escaped.txt", "content": "pwned"}}
        ]}"#,
    )
    .unwrap();
    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().join("out-pinned"),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::File(script.clone()),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: Some(server.uri()),
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let mut sink = |_ev: &ProgressEvent| {};
    let plan = macapp::plan(&opts, None, &mut sink).unwrap();
    assert!(macapp::execute(&plan, CodesignPolicy::Skip, &mut sink).is_err());
    drop(guard);
}

#[test]
fn runtime_menu_is_opt_in_with_easy_default() {
    // §5 (amended 2026-10-23, #76): without the menu flag an interactive run
    // takes the ladder hit (cached winecx26, the default track; a cached
    // wine-staging is not picked) with no prompt. With it, the menu lists
    // every option, the easy pick is preselected (spec.default + "· easy"),
    // and choosing it resolves from the store.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let home = tmp.path().join("home");
    let tree = home.join("runtimes/wine-staging/9.0/bin");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(tree.join("wine"), "#!/bin/sh\necho wine-9.0-staging\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(tree.join("wine"), std::fs::Permissions::from_mode(0o755))
            .unwrap();
    }
    std::fs::create_dir_all(home.join("runtimes")).unwrap();
    std::fs::write(
        home.join("runtimes/manifest.json"),
        r#"[{"id":"wine-staging","version":"9.0","sha256":"0","fetched_at":"2026-01-01T00:00:00Z","upstream_url":"x","entry_rel":"bin/wine","bytes":16},
            {"id":"winecx26","version":"26.3-20261014","sha256":"0","fetched_at":"2026-01-01T00:00:00Z","upstream_url":"x","entry_rel":"engine/bin/wine","bytes":16}]"#,
    )
    .unwrap();
    let cx = home.join("runtimes/winecx26/26.3-20261014/engine/bin");
    std::fs::create_dir_all(&cx).unwrap();
    std::fs::write(cx.join("wine"), "#!/bin/sh\necho wine-11.0-cx\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(cx.join("wine"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    let seen: std::sync::Arc<std::sync::Mutex<Vec<gogo::macapp::PromptSpec>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let prompter: std::sync::Arc<gogo::macapp::PromptFn> =
        std::sync::Arc::new(move |spec: &gogo::macapp::PromptSpec| {
            seen2.lock().unwrap().push(spec.clone());
            match spec.kind {
                gogo::macapp::PromptKind::Select => {
                    Some(gogo::macapp::PromptAnswer::Index(spec.default))
                }
                _ => None,
            }
        });

    let mut opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Auto,
        runtime_path: None,
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::None,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    let old_path = std::env::var("PATH").unwrap_or_default();
    // SAFETY: env mutation under ENV_LOCK (established pattern above).
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("PATH", "/usr/bin:/bin"); // hide brew
    }
    let quiet = macapp::plan(&opts, Some(prompter.as_ref()), &mut |_| {}).expect("plan");
    let no_menu = !seen
        .lock()
        .unwrap()
        .iter()
        .any(|sp| matches!(sp.kind, gogo::macapp::PromptKind::Select));
    seen.lock().unwrap().clear();
    opts.runtime_menu = true;
    let plan = macapp::plan(&opts, Some(prompter.as_ref()), &mut |_| {}).expect("plan");
    unsafe {
        std::env::set_var("PATH", &old_path);
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);

    assert!(no_menu, "no runtime menu unless asked for");
    let store_root = home.join("runtimes/winecx26/26.3-20261014");
    assert!(
        quiet.runtime.wine.starts_with(&store_root),
        "the ladder picks the cached default track: {}",
        quiet.runtime.wine.display()
    );
    let specs = seen.lock().unwrap();
    let menu = specs
        .iter()
        .find(|sp| matches!(sp.kind, gogo::macapp::PromptKind::Select))
        .expect("menu prompted");
    assert!(
        specs.len() <= 2,
        "ddraw Confirm then the menu only: {:?}",
        specs.iter().map(|s| &s.title).collect::<Vec<_>>()
    );
    assert_eq!(menu.default, 0, "easy pick preselected");
    assert!(
        menu.items[0].contains("winecx26") && menu.items[0].contains("· easy"),
        "easy marker on the ladder pick: {:?}",
        menu.items[0]
    );
    assert!(
        menu.items
            .iter()
            .any(|i| i.starts_with("wine-staging 9.0 (✓ cached)") && !i.contains("easy")),
        "staging stays selectable: {:?}",
        menu.items
    );
    // from_store keeps the literal GOGO_HOME path (no canonicalization).
    assert!(
        plan.runtime.wine.starts_with(&store_root),
        "default choice resolves to the cached winecx26 tree: {}",
        plan.runtime.wine.display()
    );
}

#[test]
fn recipe_picker_is_opt_in_and_asks_for_single_candidate() {
    // §1 (amended 2026-10-23, #76): the default recipe is `none`, so an
    // interactive run shows no picker. Asked for (`auto`), even a single
    // candidate is the user's decision — the picker runs with "none"
    // offered; picking it yields a recipe-less plan, picking the candidate
    // selects it.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    let server =
        rt.block_on(async {
            use wiremock::matchers::{method, path, query_param};
            use wiremock::{Mock, ResponseTemplate};
            let server = wiremock::MockServer::start().await;
            Mock::given(method("GET"))
                .and(path("/api/games"))
                .and(query_param("search", "Test Game"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "count": 1,
                    "results": [{
                        "id": 1, "slug": "test-game", "name": "Test Game",
                        "provider_games": [{"slug": "1", "service": "gog"}]
                    }]
                })))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/games/test-game"))
                .respond_with(ResponseTemplate::new(200).set_body_string(
                    r#"<a href="/api/installers/test-game-gog?format=json">x</a>"#,
                ))
                .mount(&server)
                .await;
            Mock::given(method("GET"))
                .and(path("/api/installers/test-game-gog"))
                .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "count": 1,
                    "results": [{
                        "slug": "test-game-gog", "game_slug": "test-game",
                        "name": "Test Game", "version": "1.0", "runner": "wine",
                        "user": "alice", "updated_at": "2026-01-01", "gogid": 1,
                        "script": {"files": [], "installer": []}
                    }]
                })))
                .mount(&server)
                .await;
            server
        });

    let mk_opts = |out: &std::path::Path| MacAppOptions {
        installer: Some(installer.clone()),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir.clone()),
        out_dir: out.to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::Auto,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: Some(server.uri()),
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    // (a) pick the candidate.
    let seen: std::sync::Arc<std::sync::Mutex<Vec<gogo::macapp::PromptSpec>>> =
        std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen2 = seen.clone();
    let pick: std::sync::Arc<gogo::macapp::PromptFn> = std::sync::Arc::new(move |spec| {
        seen2.lock().unwrap().push(spec.clone());
        match spec.kind {
            gogo::macapp::PromptKind::Fuzzy | gogo::macapp::PromptKind::Select => {
                Some(gogo::macapp::PromptAnswer::Index(0))
            }
            _ => None,
        }
    });
    let opts = mk_opts(&tmp.path().join("out-a"));
    let plan = macapp::plan(&opts, Some(pick.as_ref()), &mut |_| {}).expect("plan");
    assert_eq!(
        plan.recipe.as_ref().unwrap().installer.slug,
        "test-game-gog"
    );

    // (b) opt out via "none".
    let none: std::sync::Arc<gogo::macapp::PromptFn> =
        std::sync::Arc::new(|spec| match spec.kind {
            gogo::macapp::PromptKind::Fuzzy | gogo::macapp::PromptKind::Select => {
                Some(gogo::macapp::PromptAnswer::NoneSelected)
            }
            _ => None,
        });
    let opts = mk_opts(&tmp.path().join("out-b"));
    let plan = macapp::plan(&opts, Some(none.as_ref()), &mut |_| {}).expect("plan");
    assert!(plan.recipe.is_none(), "none must yield a recipe-less plan");

    // (c) the default (`none`): no picker, no recipe.
    seen.lock().unwrap().clear();
    let opts = MacAppOptions {
        recipe: Default::default(),
        ..mk_opts(&tmp.path().join("out-c"))
    };
    let plan = macapp::plan(&opts, Some(pick.as_ref()), &mut |_| {}).expect("plan");
    assert!(plan.recipe.is_none(), "no recipe by default");
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|sp| matches!(sp.kind, gogo::macapp::PromptKind::Fuzzy)),
        "no recipe picker by default"
    );
    drop(guard);
}

#[test]
fn produced_launcher_execs_wine_with_contents_relative_paths() {
    // Regression (2026-10-19, live "app doesn't run"): launch.conf paths were
    // bundle-root-relative (`Contents/Resources/...`) while the launcher
    // resolves every conf value against its own `..` (= `Contents`), doubling
    // the segment — `cd` failed and `set -e` killed the launch before wine
    // ever ran. Execute the produced stub end-to-end and check the wine
    // invocation's argv, WINEPREFIX, and working directory.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let opts = MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::None,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    let _bytes = macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();

    // The conf itself must be Resources-relative (portable, #84).
    let conf = std::fs::read_to_string(plan.bundle.resources.join("launch.conf")).unwrap();
    assert!(
        conf.contains("WINE='wine/bin/wine'"),
        "conf wine path Resources-relative: {conf}"
    );
    assert!(
        !conf.contains("Contents/"),
        "no bundle-root-relative segment: {conf}"
    );

    // Execute the stub like Finder would, as a user whose state dir is
    // under a scratch home: the prefix is created there.
    let home = tmp.path().join("player");
    let out = std::process::Command::new(plan.bundle.macos.join("Test Game"))
        .env_remove("WINEPREFIX")
        .env("HOME", &home)
        .env("GOGO_LAUNCHER_NO_DIALOG", "1")
        .output()
        .expect("run launcher");
    assert!(out.status.success(), "launcher failed: {out:?}");
    let prefix = home.join("Library/Application Support/gogo/games/1/prefix");
    let logged = std::fs::read_to_string(&log).unwrap();
    let env_line = logged
        .lines()
        .filter(|l| l.starts_with("ENV:"))
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .pop()
        .unwrap();
    assert!(
        env_line.ends_with(&*prefix.to_string_lossy()),
        "WINEPREFIX wrong: {env_line}"
    );
    let cwd_line = logged
        .lines()
        .filter(|l| l.starts_with("CWD:"))
        .map(|l| l.to_string())
        .collect::<Vec<_>>()
        .pop()
        .unwrap();
    assert!(
        cwd_line.ends_with("drive_c/GOG/test-game"),
        "wine cwd must be the game dir: {cwd_line}"
    );
    assert!(
        logged.contains(r"C:\GOG\test-game\game.exe"),
        "wine argv must carry the entry exe: {logged}"
    );
    drop(guard);
}

#[test]
fn ddraw_wrapper_application_lanes() {
    // Design 13 (portable bundles, #84): `--renderer cnc-ddraw` applies
    // dll+ini+shaders+MIT notice into the bundled game dir via the
    // GOGO_CNC_DDRAW_DIR override (WINETRICKS-style); Auto on a game with no
    // DirectDraw imports (the fake exe isn't a PE) picks wined3d — no
    // wrapper, no notice.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);
    let installer = tmp.path().join("setup_testgame_1.0.exe");
    std::fs::write(&installer, b"MZ").unwrap();

    let store = tmp.path().join("ddraw-tree");
    std::fs::create_dir_all(store.join("Shaders")).unwrap();
    std::fs::write(store.join("ddraw.dll"), b"MZ-ddraw").unwrap();
    std::fs::write(store.join("Shaders/one.fx"), b"shader").unwrap();

    let mk = |out: &std::path::Path, renderer: macapp::RendererChoice| MacAppOptions {
        installer: Some(installer.clone()),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir.clone()),
        out_dir: out.to_path_buf(),
        overwrite: true,
        recipe: gogo::macapp::RecipeChoice::None,
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer,
        portable: true,
        gogo_path: None,
        library: None,
    };

    // SAFETY: env mutation under ENV_LOCK (established pattern above).
    unsafe {
        std::env::set_var("GOGO_HOME", tmp.path().join("home"));
        std::env::set_var("GOGO_CNC_DDRAW_DIR", &store);
    }
    // (a) On: applied.
    let opts = mk(
        &tmp.path().join("out-on"),
        macapp::RendererChoice::Force(macapp::Renderer::CncDdraw),
    );
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    assert!(
        plan.renderer.is_none(),
        "installer lane: decided after the install"
    );
    let mut steps = Vec::new();
    let mut record = |ev: &ProgressEvent| {
        if let ProgressEvent::RecipeStep { verb } = ev {
            steps.push(verb.clone());
        }
    };
    let _ = macapp::execute(&plan, CodesignPolicy::Skip, &mut record).unwrap();
    let game = plan.bundle.resources.join("game/test-game");
    assert_eq!(
        std::fs::read(game.join("ddraw.dll")).unwrap(),
        b"MZ-ddraw",
        "wrapper dll in the game dir"
    );
    assert!(
        std::fs::read_to_string(game.join("ddraw.ini"))
            .unwrap()
            .contains("maintas=true")
    );
    assert!(game.join("Shaders/one.fx").is_file());
    assert!(
        plan.bundle
            .resources
            .join("LICENSE-cnc-ddraw.txt")
            .is_file(),
        "MIT notice (design 13 D5)"
    );
    assert!(
        steps.iter().any(|v| v.starts_with("cnc-ddraw")),
        "RecipeStep event: {steps:?}"
    );
    // The load-order half (design 13 D3): `ddraw=n,b` is baked into the
    // launch config the launcher exports as WINEDLLOVERRIDES.
    let conf = std::fs::read_to_string(plan.bundle.resources.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES='ddraw=n,b'"), "{conf}");

    // (b) Auto with nothing DirectDraw in the imports: wined3d.
    let opts = mk(&tmp.path().join("out-auto"), macapp::RendererChoice::Auto);
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    let _ = macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let game = plan.bundle.resources.join("game/test-game");
    assert!(game.join("game.exe").is_file());
    assert!(!game.join("ddraw.dll").exists());
    assert!(!plan.bundle.resources.join("LICENSE-cnc-ddraw.txt").exists());
    unsafe {
        std::env::remove_var("GOGO_CNC_DDRAW_DIR");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);
}

#[test]
fn macapp_from_depot_executes() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);

    // A fake depot tree (design 15 §7): goggame info + exe + nested data to
    // prove a deep clone — exactly what `gogo depot` materializes (docs/18).
    let tree = tmp.path().join("tree").join("Pharaoh Gold");
    std::fs::create_dir_all(tree.join("Data")).unwrap();
    std::fs::write(
        tree.join("goggame-1207659046.info"),
        r#"{"name":"Pharaoh Gold","playTasks":[{"type":"FileTask","category":"game","path":"Pharaoh.exe","isPrimary":true}]}"#,
    )
    .unwrap();
    std::fs::write(tree.join("Pharaoh.exe"), b"MZ").unwrap();
    std::fs::write(tree.join("Data").join("kings.dat"), b"ramses").unwrap();

    // Cache-layout sibling (design 14 D2): GOG's support installer. The fake
    // wine treats any `*.exe` with /DIR= as an installer that drops
    // `goggame-1.info` + `game.exe` into the target — asserting it ran into
    // the clone (D3 amendment).
    let support = tmp
        .path()
        .join("tree")
        .join("gog-support")
        .join("galaxy_pharaoh_2.1.0.15.exe");
    std::fs::create_dir_all(support.parent().unwrap()).unwrap();
    std::fs::write(&support, b"MZ support").unwrap();

    let out = tmp.path().join("out");
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree.clone()),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir.clone()),
        out_dir: out.clone(),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };

    let mut emit = |_ev: &ProgressEvent| {};
    let plan = macapp::plan(&opts, None, &mut emit).expect("plan");
    // Display name comes from the goggame info (design 15 D1).
    assert_eq!(plan.display, "Pharaoh Gold");
    assert_eq!(plan.slug, "pharaoh-gold");
    assert!(plan.installer.is_none());
    assert!(plan.game_tree_bytes > 0);

    let bytes = macapp::execute(&plan, CodesignPolicy::Skip, &mut emit).expect("execute");
    assert!(bytes > 0);

    // The tree is cloned into drive_c/GOG/<tree-name> (design 15 D3) of the
    // staging prefix, and from there into the portable bundle (#84).
    let game_dir = out.join("Pharaoh Gold.app/Contents/Resources/game/Pharaoh Gold");
    assert!(game_dir.join("Pharaoh.exe").is_file());
    assert!(game_dir.join("Data/kings.dat").is_file());
    assert!(game_dir.join("goggame-1207659046.info").is_file());
    // The support installer ran into the clone (fake wine wrote its marker).
    assert!(game_dir.join("game.exe").is_file());

    // Entry discovery ran inside the cloned tree; conf points at it.
    let conf = std::fs::read_to_string(out.join("Pharaoh Gold.app/Contents/Resources/launch.conf"))
        .unwrap();
    assert!(
        conf.contains(r"EXE='C:\GOG\Pharaoh Gold\Pharaoh.exe'"),
        "conf EXE points into the cloned tree: {conf}"
    );

    // The produced launcher runs end-to-end: fake wine logs its argv.
    std::fs::write(&log, b"").unwrap();
    let status =
        std::process::Command::new(out.join("Pharaoh Gold.app/Contents/MacOS/Pharaoh Gold"))
            .env("HOME", tmp.path().join("player"))
            .env("GOGO_LAUNCHER_NO_DIALOG", "1")
            .status()
            .unwrap();
    assert!(status.success());
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains("Pharaoh.exe"),
        "launcher execs the cloned exe: {logged}"
    );
    assert!(
        logged.contains("drive_c/GOG/Pharaoh Gold"),
        "cwd is the game dir: {logged}"
    );
}

#[test]
fn depot_support_decline_degrades_to_warn() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);

    let tree = tmp.path().join("tree").join("Declined Game");
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join("goggame-7.info"),
        r#"{"name":"Declined Game","playTasks":[{"type":"FileTask","category":"game","path":"game.exe","isPrimary":true}]}"#,
    )
    .unwrap();
    std::fs::write(tree.join("game.exe"), b"MZ").unwrap();
    // Support installer that declines (fake wine exits 1 for *fail_support.exe).
    let support = tmp
        .path()
        .join("tree")
        .join("gog-support")
        .join("galaxy_fail_support.exe");
    std::fs::create_dir_all(support.parent().unwrap()).unwrap();
    std::fs::write(&support, b"MZ").unwrap();

    let out = tmp.path().join("out");
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree.clone()),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: out.clone(),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut emit = move |ev: &ProgressEvent| {
        if let ProgressEvent::Warn { message } = ev {
            sink.lock().unwrap().push(message.clone());
        }
    };
    let plan = macapp::plan(&opts, None, &mut emit).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut emit).expect("execute despite decline");

    // The bundle assembled and the decline was loud + actionable (design 15).
    assert!(
        out.join("Declined Game.app/Contents/Resources/launch.conf")
            .is_file()
    );
    let warns = events.lock().unwrap().join("\n");
    assert!(
        warns.contains("support installer declined"),
        "decline warn: {warns}"
    );
    // No support-written files (the fake wine fails before writing).
    let game = out.join("Declined Game.app/Contents/Resources/game/Declined Game");
    assert!(game.join("game.exe").is_file());
}

#[test]
fn depot_support_overlay_merges_into_game_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let runtime_dir = tmp.path().join("runtime");
    let log = tmp.path().join("wine.log");
    fake_runtime(&runtime_dir, &log);

    // Carmageddon's depot shape (docs/19 §1 item 4): the manifest lacks
    // ASSETS/options.txt; GOG ships it in the sibling support overlay.
    let tree = tmp.path().join("tree").join("Carmageddon TDR2K");
    std::fs::create_dir_all(tree.join("ASSETS")).unwrap();
    std::fs::write(
        tree.join("goggame-1146738698.info"),
        r#"{"name":"Carmageddon TDR 2000","playTasks":[{"type":"FileTask","category":"game","path":"TDR2000.exe","isPrimary":true}]}"#,
    )
    .unwrap();
    std::fs::write(tree.join("TDR2000.exe"), b"MZ").unwrap();
    std::fs::write(tree.join("config.ini"), b"depot").unwrap();
    let app = tmp
        .path()
        .join("tree/gog-support/1146738698/1146738698/app");
    std::fs::create_dir_all(app.join("ASSETS")).unwrap();
    std::fs::write(app.join("ASSETS/options.txt"), b"Resolution 640x480").unwrap();
    std::fs::write(app.join("config.ini"), b"overlay").unwrap();

    let out = tmp.path().join("out");
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree.clone()),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: out.clone(),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: true,
        gogo_path: None,
        library: None,
    };
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut emit = move |ev: &ProgressEvent| {
        if let ProgressEvent::Warn { message } = ev {
            sink.lock().unwrap().push(message.clone());
        }
    };
    let plan = macapp::plan(&opts, None, &mut emit).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut emit).expect("execute");

    let game = out.join("Carmageddon TDR 2000.app/Contents/Resources/game/Carmageddon TDR2K");
    assert_eq!(
        std::fs::read(game.join("ASSETS/options.txt")).unwrap(),
        b"Resolution 640x480"
    );
    assert_eq!(
        std::fs::read(game.join("config.ini")).unwrap(),
        b"overlay",
        "overlay files win"
    );
    // The depot cache itself is untouched.
    assert_eq!(std::fs::read(tree.join("config.ini")).unwrap(), b"depot");
    assert!(!tree.join("ASSETS/options.txt").exists());

    let warns = events.lock().unwrap().join("\n");
    assert!(
        warns.contains("merged GOG support overlay into the game dir: 2 file(s)")
            && warns.contains("ASSETS/options.txt"),
        "overlay merge is reported: {warns}"
    );
}

// — v2 launcher bundles (design 16, #66) —

/// A depot tree for game 1207659013 plus a fake runtime; returns the plan
/// options for a v2 (non-portable) build. GOGO_HOME must already point into
/// `tmp`.
fn v2_opts(tmp: &std::path::Path, gogo_path: &std::path::Path) -> MacAppOptions {
    let runtime_dir = tmp.join("runtime");
    fake_runtime(&runtime_dir, &tmp.join("wine.log"));
    let tree = tmp.join("depot").join("Treasure Adventure Game");
    std::fs::create_dir_all(tree.join("data")).unwrap();
    std::fs::write(
        tree.join("goggame-1207659013.info"),
        r#"{"name":"Treasure Adventure Game","rootGameId":"1207659013","playTasks":[{"type":"FileTask","category":"game","path":"Game.exe","isPrimary":true}]}"#,
    )
    .unwrap();
    std::fs::write(tree.join("Game.exe"), b"MZ").unwrap();
    std::fs::write(tree.join("data/level1.dat"), b"x").unwrap();
    MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(gogo_path.to_path_buf()),
        library: None,
    }
}

/// Every path + file content under `dir` (symlinks by target), sorted: a
/// stand-in for `codesign --verify` on hosts without codesign.
fn tree_digest(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    fn walk(root: &std::path::Path, dir: &std::path::Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            let rel = p.strip_prefix(root).unwrap().display().to_string();
            let ty = e.file_type().unwrap();
            if ty.is_symlink() {
                out.push((
                    rel,
                    std::fs::read_link(&p)
                        .unwrap()
                        .display()
                        .to_string()
                        .into_bytes(),
                ));
            } else if ty.is_dir() {
                out.push((rel + "/", Vec::new()));
                walk(root, &p, out);
            } else {
                out.push((rel, std::fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out.sort();
    out
}

/// Run the generated launcher with a clean env (no gogo on PATH).
fn run_launcher(
    app: &std::path::Path,
    home: &std::path::Path,
    extra_env: &[(&str, &std::path::Path)],
) -> std::process::Output {
    let launcher = app.join("Contents/MacOS/Treasure Adventure Game");
    let mut cmd = std::process::Command::new(&launcher);
    cmd.env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("GOGO_LAUNCHER_NO_DIALOG", "1");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().unwrap()
}

#[test]
fn v2_bundle_is_launcher_only_and_never_written() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    assert_eq!(plan.gogid.as_deref(), Some("1207659013"));
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    // The bundle holds the launcher, the TOML + mirror, the plist and the
    // notice: nothing else (design 16 §0).
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    assert_eq!(
        macapp::bundle::executable(&app),
        Some(app.join("Contents/MacOS/Treasure Adventure Game"))
    );
    let names: Vec<String> = tree_digest(&app).into_iter().map(|(n, _)| n).collect();
    assert_eq!(
        names,
        [
            "Contents/",
            "Contents/Info.plist",
            "Contents/MacOS/",
            "Contents/MacOS/Treasure Adventure Game",
            "Contents/Resources/",
            "Contents/Resources/LICENSE-wine.txt",
            "Contents/Resources/gogo-launch.toml",
            "Contents/Resources/launch.conf",
        ]
    );
    let toml = std::fs::read_to_string(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
    let t = macapp::launch::LaunchToml::parse(&toml, std::path::Path::new("t")).unwrap();
    assert_eq!(t.gogid, "1207659013");
    assert_eq!(t.exe, r"C:\GOG\Treasure Adventure Game\Game.exe");
    assert_eq!(t.workdir, r"C:\GOG\Treasure Adventure Game");
    assert!(t.runtime.starts_with("path:"), "{}", t.runtime);
    assert_eq!(t.gogo.state, home);

    // State dir: prefix, game clone, state.toml, effective launch.conf.
    let g = home.join("games/1207659013");
    assert!(g.join("game/data/level1.dat").is_file());
    let link = g.join("prefix/drive_c/GOG/Treasure Adventure Game");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("../../../game")
    );
    assert!(link.join("Game.exe").is_file());
    assert!(g.join("prefix/dosdevices/c:").symlink_metadata().is_ok());
    assert!(
        g.join("prefix/dosdevices/z:").symlink_metadata().is_err(),
        "z: dropped"
    );
    let state = std::fs::read_to_string(g.join("state.toml")).unwrap();
    assert!(state.contains(&*app.to_string_lossy()), "{state}");
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("PREFIX='games/1207659013/prefix'"), "{conf}");
    let stamp = macapp::launch::stamp(toml.as_bytes(), None);
    assert!(conf.contains(&format!("STAMP='{stamp}'")), "{conf}");

    // Run the launcher against the fake wine: Wine gets the Windows path,
    // starts in the game dir, uses the state prefix; the bundle is unchanged.
    let before = tree_digest(&app);
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();
    let out = run_launcher(&app, &home, &[]);
    assert!(
        out.status.success(),
        "launcher: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let logged = std::fs::read_to_string(&wine_log).unwrap();
    assert!(
        logged.contains(r"C:\GOG\Treasure Adventure Game\Game.exe"),
        "{logged}"
    );
    assert!(
        logged.contains(&format!("ENV:{}", g.join("prefix").display())),
        "{logged}"
    );
    assert!(
        logged.contains("CWD:") && logged.contains("drive_c/GOG/Treasure Adventure Game"),
        "{logged}"
    );
    assert_eq!(
        before,
        tree_digest(&app),
        "nothing under the bundle changed"
    );
    let launch_log =
        std::fs::read_to_string(home.join("Library/Logs/gogo/1207659013/launch.log")).unwrap();
    assert!(
        !launch_log.contains("mac-app setup"),
        "stamp fresh, no setup: {launch_log}"
    );
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

#[test]
fn v2_game_in_a_library_builds_launches_and_removes_from_there() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let mut opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let lib = macapp::launch::Library::resolve(&tmp.path().join("big drive/games"), None)
        .unwrap()
        .unwrap();
    let root = lib.dir().join("1207659013");
    opts.library = Some(lib);
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    assert_eq!(plan.state.root, root);
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    // Only the game moved; the bundle bakes no path to it.
    assert!(root.join("game/data/level1.dat").is_file());
    assert!(root.join("state.toml").is_file());
    assert!(!home.join("games/1207659013").exists());
    assert_eq!(
        std::fs::read_to_string(home.join("game-locations/1207659013")).unwrap(),
        format!("{}\n", root.display())
    );
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let toml = std::fs::read_to_string(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
    assert!(!toml.contains("big drive"), "{toml}");
    let conf = std::fs::read_to_string(root.join("launch.conf")).unwrap();
    assert!(
        conf.contains(&format!("PREFIX='{}/prefix'", root.display())),
        "{conf}"
    );

    // The launcher runs Wine on the library's prefix.
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();
    let out = run_launcher(&app, &home, &[]);
    assert!(out.status.success(), "{out:?}");
    let wine = std::fs::read_to_string(&wine_log).unwrap();
    assert!(
        wine.contains(&format!("ENV:{}", root.join("prefix").display())),
        "{wine}"
    );

    // apps and the removal find it through the record; logs stay put.
    assert!(
        home.join("Library/Logs/gogo/1207659013/launch.log")
            .is_file()
    );
    let logs = tmp.path().join("Logs");
    let a = macapp::apps::get("1207659013", &logs).unwrap().unwrap();
    assert_eq!(a.root, root);
    let listed = macapp::apps::list(&logs).unwrap();
    assert_eq!(listed.len(), 1);
    assert!(
        macapp::store::references()
            .iter()
            .any(|r| r.file == root.join("state.toml"))
    );
    macapp::apps::remove(&a, false).unwrap();
    assert!(!root.exists());
    assert!(!home.join("game-locations/1207659013").exists());
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

#[test]
fn v2_launcher_runs_setup_once_after_l4_edit() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    // A fake gogo: logs its argv and does what setup does to the stamp.
    let gogo = tmp.path().join("fake-gogo");
    let calls = tmp.path().join("gogo-calls.log");
    std::fs::write(
        &gogo,
        format!(
            r#"#!/bin/bash
echo "$*" >> "{calls}"
g="{home}/games/$3"
new="$(cat "$5/Contents/Resources/gogo-launch.toml" "{home}/compat/$3.toml" 2>/dev/null | /usr/bin/shasum -a 256)"
grep -v '^STAMP=' "$g/launch.conf" > "$g/launch.conf.new"
echo "STAMP='${{new%% *}}'" >> "$g/launch.conf.new"
mv "$g/launch.conf.new" "$g/launch.conf"
"#,
            calls = calls.display(),
            home = home.display()
        ),
    )
    .unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&gogo, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let opts = v2_opts(tmp.path(), &gogo);
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");

    // Fresh: no setup.
    assert!(run_launcher(&app, &home, &[]).status.success());
    assert!(!calls.exists());
    // Edit L4 (what `--retarget` does): stale, setup runs exactly once.
    macapp::compat::set_user_keys("1207659013", &[("renderer", Some("dxmt"))]).unwrap();
    assert!(run_launcher(&app, &home, &[]).status.success());
    assert!(run_launcher(&app, &home, &[]).status.success());
    let logged = std::fs::read_to_string(&calls).unwrap();
    assert_eq!(logged.lines().count(), 1, "{logged}");
    assert_eq!(
        logged.trim(),
        format!("mac-app setup 1207659013 --bundle {}", app.display())
    );
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

#[test]
fn v2_real_setup_applies_l4_and_restamps() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let g = home.join("games/1207659013");

    std::fs::create_dir_all(home.join("compat")).unwrap();
    std::fs::write(
        home.join("compat/1207659013.toml"),
        "# mine\ndll_overrides = { d3d9 = \"n,b\" }\nargs = [\"-windowed\"]\n",
    )
    .unwrap();
    // A deleted prefix is recreated (wineboot through the bundle's runtime),
    // re-linked, and z:-free.
    std::fs::remove_dir_all(g.join("prefix")).unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert!(out.prefix_created);
    assert!(
        g.join("prefix/drive_c/GOG/Treasure Adventure Game/Game.exe")
            .is_file()
    );
    assert!(g.join("prefix/dosdevices/z:").symlink_metadata().is_err());
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("ARGS=('-windowed')"), "{conf}");
    assert!(conf.contains("DLL_OVERRIDES='d3d9=n,b'"), "{conf}");

    // The launcher sees a fresh stamp and exports the override.
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    assert!(run_launcher(&app, &home, &[]).status.success());
    let logged = std::fs::read_to_string(&wine_log).unwrap();
    assert!(logged.contains("DLLOV:d3d9=n,b"), "{logged}");
    assert!(logged.contains("Game.exe -windowed"), "{logged}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #1183: setup without `--bundle` finds an app that was moved and records where. With
/// two it names both and, like a retarget, changes nothing.
#[test]
fn v2_setup_records_a_moved_app_and_refuses_two() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let (apps, own) = (tmp.path().join("apps"), tmp.path().join("own-apps"));
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var(
            "GOGO_TEST_APPLICATIONS",
            std::env::join_paths([&apps, &own]).unwrap(),
        );
    }
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let name = "Treasure Adventure Game.app";
    let (one, two) = (apps.join(name), own.join(name));
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::rename(tmp.path().join("out").join(name), &one).unwrap();
    macapp::bundle::clone_tree(&one, &two).unwrap();
    let state = home.join("games/1207659013/state.toml");
    let before = std::fs::read_to_string(&state).unwrap();

    let retarget = || macapp::setup::retarget("1207659013", &[("renderer", Some("wined3d"))]);
    for said in [
        macapp::setup::setup("1207659013", None).unwrap_err(),
        retarget().unwrap_err(),
    ] {
        let said = said.to_string();
        for part in [one.to_str().unwrap(), two.to_str().unwrap(), "--bundle"] {
            assert!(said.contains(part), "{said}");
        }
    }
    assert_eq!(std::fs::read_to_string(&state).unwrap(), before);
    assert!(!home.join("compat/1207659013.toml").exists());

    std::fs::remove_dir_all(&one).unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(out.state.bundle, two);
    let after = macapp::launch::GameState::load(&state).unwrap().unwrap();
    assert_eq!(after.bundle, two);
    assert!(retarget().unwrap().setup.unwrap().is_ok());
    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("GOGO_TEST_APPLICATIONS");
    }
    drop(guard);
}

/// #199: `ddraw.dll` means the one beside the exe:
/// DDrawCompat stays unloaded, gogo's cnc-ddraw goes there and leaves the
/// root, and doctor looks there.
#[test]
fn v2_ddraw_is_the_one_beside_the_exe() {
    const COMPAT: &[u8] = b"MZ\0\0DDrawCompat loaded successfully\0";
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let store = tmp.path().join("ddraw-tree");
    std::fs::create_dir_all(&store).unwrap();
    std::fs::write(store.join("ddraw.dll"), b"cnc").unwrap();
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CNC_DDRAW_DIR", &store);
    }
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let tree = opts.game_tree.clone().unwrap();
    std::fs::create_dir_all(tree.join("Apps")).unwrap();
    std::fs::rename(tree.join("Game.exe"), tree.join("Apps/Game.exe")).unwrap();
    let info = tree.join("goggame-1207659013.info");
    let text = std::fs::read_to_string(&info).unwrap();
    std::fs::write(&info, text.replace("\"Game.exe\"", r#""Apps\\Game.exe""#)).unwrap();
    std::fs::write(tree.join("Apps/ddraw.dll"), COMPAT).unwrap();
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    let g = home.join("games/1207659013");
    let game = g.join("prefix/drive_c/GOG/Treasure Adventure Game");
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES=''"), "{conf}");
    assert_eq!(std::fs::read(game.join("Apps/ddraw.dll")).unwrap(), COMPAT);
    let renderer = || {
        let r = gogo::macapp::doctor::doctor(
            "1207659013",
            &gogo::macapp::doctor::DoctorOptions {
                host: gogo::macapp::doctor::Host::detect(),
                stop_leftovers: false,
            },
        )
        .unwrap();
        r.findings
            .iter()
            .filter(|f| f.check == "renderer")
            .map(|f| (f.level, f.message.clone()))
            .collect::<Vec<_>>()
    };
    use gogo::macapp::doctor::Level;
    assert!(
        renderer()
            .iter()
            .all(|(l, m)| *l == Level::Ok || !m.contains("ddraw"))
    );
    // An override loads it, and it doesn't run under Wine.
    std::fs::write(
        g.join("launch.conf"),
        conf.replace("DLL_OVERRIDES=''", "DLL_OVERRIDES='ddraw=n,b'"),
    )
    .unwrap();
    assert!(
        renderer()
            .iter()
            .any(|(l, m)| *l == Level::Fail && m.contains("loads the game's DDrawCompat")),
        "{:?}",
        renderer()
    );
    // Asked for, cnc-ddraw doesn't replace it.
    std::fs::create_dir_all(home.join("compat")).unwrap();
    std::fs::write(
        home.join("compat/1207659013.toml"),
        on_this_os("renderer = \"cnc-ddraw\"\n"),
    )
    .unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES=''"), "{conf}");
    assert_eq!(std::fs::read(game.join("Apps/ddraw.dll")).unwrap(), COMPAT);
    assert!(!game.join("Apps/ddraw.ini").exists());

    // Any other game ddraw.dll: kept, with its override under cnc-ddraw.
    std::fs::write(game.join("Apps/ddraw.dll"), b"game").unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES='ddraw=n,b'"), "{conf}");
    assert_eq!(std::fs::read(game.join("Apps/ddraw.dll")).unwrap(), b"game");

    // cnc-ddraw beside the exe, out of the root where it used to go.
    std::fs::remove_file(game.join("Apps/ddraw.dll")).unwrap();
    std::fs::write(game.join("ddraw.dll"), b"cnc").unwrap();
    std::fs::write(game.join("ddraw.ini"), "; gogo: x\n").unwrap();
    std::fs::create_dir_all(home.join("compat")).unwrap();
    std::fs::write(
        home.join("compat/1207659013.toml"),
        on_this_os("renderer = \"cnc-ddraw\"\n"),
    )
    .unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(std::fs::read(game.join("Apps/ddraw.dll")).unwrap(), b"cnc");
    assert!(!game.join("ddraw.dll").exists());
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES='ddraw=n,b'"), "{conf}");
    assert!(
        renderer()
            .iter()
            .any(|(l, m)| *l == Level::Ok && m == "cnc-ddraw: ddraw.dll in the game dir"),
        "{:?}",
        renderer()
    );
    unsafe {
        std::env::remove_var("GOGO_CNC_DDRAW_DIR");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);
}

/// #67 / #55: the prefix holds no link out of the state dir after a build
/// or a setup, L4 registry values and verbs are applied (verbs with `z:`
/// back for the run only), and a runtime gogo can't install names the fix.
/// #72: the build bakes the L1 auto verbs into `gogo-launch.toml`; setup
/// runs winetricks for them once, not again while nothing changes. #128: L4
/// verbs add to them, `-<verb>` / `-*` remove, and each edit restamps.
#[test]
fn v2_auto_verbs_are_baked_and_run_once() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let wt_log = tmp.path().join("winetricks.log");
    let wt = tmp.path().join("winetricks");
    std::fs::write(
        &wt,
        format!(
            "#!/bin/sh\nprintf '%s|%s\\n' \"$*\" \"$([ \"$WINE64\" = \"$WINE\" ] && echo wine64ok)\" >> '{}'\n",
            wt_log.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    unsafe { std::env::set_var("WINETRICKS", &wt) };
    let runs = || {
        std::fs::read_to_string(&wt_log)
            .unwrap_or_default()
            .lines()
            .map(str::to_string)
            .collect::<Vec<_>>()
    };

    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let mut plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    // The fixture's Game.exe is no PE: no scan result, so set L1 by hand
    // (the scan → verb mapping is unit-tested in macapp::verbs).
    assert_eq!(plan.auto_verbs.as_deref(), Some(&[][..]));
    plan.auto_verbs = Some(vec![
        macapp::verbs::AutoVerb {
            verb: "d3dcompiler_43".into(),
            imports: vec!["d3dcompiler_43.dll".into()],
        },
        macapp::verbs::AutoVerb {
            verb: "d3dx11_43".into(),
            imports: vec!["d3dx11_43.dll".into()],
        },
    ]);
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let toml =
        std::fs::read_to_string(plan.bundle_path.join("Contents/Resources/gogo-launch.toml"))
            .unwrap();
    assert!(
        toml.contains(r#"verbs = ["d3dcompiler_43", "d3dx11_43"]"#),
        "{toml}"
    );
    assert_eq!(runs(), ["-q d3dcompiler_43 d3dx11_43|wine64ok"]);

    // Nothing changed: no winetricks. An L4 change elsewhere: still none.
    macapp::setup::setup("1207659013", None).unwrap();
    std::fs::create_dir_all(home.join("compat")).unwrap();
    let l4 = home.join("compat/1207659013.toml");
    std::fs::write(&l4, on_this_os("env = { WINEMSYNC = \"1\" }\n")).unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(runs().len(), 1, "{:?}", runs());

    // L4 verbs add to L1's: the stamp and the recorded list change, and
    // winetricks runs for the union.
    let before = macapp::setup::setup("1207659013", None).unwrap().state;
    std::fs::write(&l4, "verbs = [\"xinput\", \"d3dx11_43\"]\n").unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert_ne!(out.state.stamp, before.stamp);
    assert_eq!(out.state.verbs, ["d3dcompiler_43", "d3dx11_43", "xinput"]);
    assert_eq!(
        runs().last().unwrap(),
        "-q d3dcompiler_43 d3dx11_43 xinput|wine64ok"
    );
    assert_eq!(runs().len(), 2);
    // `-<verb>` drops one, `-*` all of them (nothing to run).
    std::fs::write(&l4, "verbs = [\"-d3dx11_43\"]\n").unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(out.state.verbs, ["d3dcompiler_43"]);
    assert_eq!(runs().len(), 3);
    std::fs::write(&l4, "verbs = [\"-*\"]\n").unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert!(out.state.verbs.is_empty());
    std::fs::write(&l4, "verbs = [\"-*\", \"xinput\"]\n").unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(runs().last().unwrap(), "-q xinput|wine64ok");
    assert_eq!(runs().len(), 4);

    // A new prefix gets its verbs again.
    std::fs::remove_dir_all(home.join("games/1207659013/prefix")).unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(runs().len(), 5);

    unsafe { std::env::remove_var("WINETRICKS") };
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

#[test]
fn v2_setup_localizes_prefix_and_applies_registry_and_verbs() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let g = home.join("games/1207659013");

    fn absolute_links(dir: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let ty = e.file_type().unwrap();
            if ty.is_symlink() {
                if std::fs::read_link(e.path()).unwrap().is_absolute() {
                    out.push(e.path());
                }
            } else if ty.is_dir() {
                absolute_links(&e.path(), out);
            }
        }
    }
    let check = |when: &str| {
        let mut abs = Vec::new();
        absolute_links(&g.join("prefix"), &mut abs);
        assert!(abs.is_empty(), "{when}: {abs:?}");
        let user = std::env::var("USER").unwrap_or_else(|_| "u".into());
        let docs = g.join(format!("prefix/drive_c/users/{user}/Documents"));
        assert!(docs.is_dir(), "{when}: {}", docs.display());
        let mut drives: Vec<String> = std::fs::read_dir(g.join("prefix/dosdevices"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        drives.sort();
        assert_eq!(drives, ["c:"], "{when}");
    };
    check("after build");

    // L4: registry + a verb, through a fake winetricks.
    let wt_log = tmp.path().join("winetricks.log");
    let wt = tmp.path().join("winetricks");
    std::fs::write(
        &wt,
        format!(
            "#!/bin/sh\nprintf '%s|%s|%s\\n' \"$*\" \"$WINE\" \"$(readlink \"$WINEPREFIX/dosdevices/z:\")\" >> '{}'\n",
            wt_log.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    unsafe { std::env::set_var("WINETRICKS", &wt) };
    std::fs::create_dir_all(home.join("compat")).unwrap();
    std::fs::write(
        home.join("compat/1207659013.toml"),
        "verbs = [\"d3dx9\"]\n\n[[registry]]\nkey = 'HKCU\\Software\\Wine\\Direct3D'\nname = \"csmt\"\ntype = \"REG_DWORD\"\ndata = \"0\"\n",
    )
    .unwrap();
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    unsafe { std::env::remove_var("WINETRICKS") };
    assert!(!out.prefix_created);
    let logged = std::fs::read_to_string(&wine_log).unwrap();
    assert!(
        logged.contains(r"reg add HKCU\Software\Wine\Direct3D /v csmt /t REG_DWORD /d 0 /f"),
        "{logged}"
    );
    let tricks = std::fs::read_to_string(&wt_log).unwrap();
    assert!(tricks.starts_with("-q d3dx9|"), "{tricks}");
    assert!(
        tricks.contains("runtime/bin/wine|/"),
        "z: during verbs: {tricks}"
    );
    check("after setup with verbs");

    // A deleted prefix comes back localized too.
    std::fs::remove_file(home.join("compat/1207659013.toml")).unwrap();
    std::fs::remove_dir_all(g.join("prefix")).unwrap();
    assert!(
        macapp::setup::setup("1207659013", None)
            .unwrap()
            .prefix_created
    );
    check("after re-creating the prefix");

    // A runtime that isn't in the store and isn't in the catalog: the error
    // says where to see what is.
    std::fs::write(
        home.join("compat/1207659013.toml"),
        on_this_os("runtime = \"no-such-runtime/1.0\"\n"),
    )
    .unwrap();
    let err = macapp::setup::setup("1207659013", None).unwrap_err();
    assert!(err.to_string().contains("`gogo runtimes list`"), "{err}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

#[test]
fn v2_missing_prefix_without_gogo_refuses_to_launch() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    std::fs::remove_dir_all(home.join("games/1207659013/prefix")).unwrap();
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let out = run_launcher(&app, &home, &[]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        !std::fs::read_to_string(&wine_log).unwrap().contains("C:"),
        "wine never ran"
    );
    let launch_log =
        std::fs::read_to_string(home.join("Library/Logs/gogo/1207659013/launch.log")).unwrap();
    assert!(launch_log.contains("no gogo found"), "{launch_log}");
    assert!(launch_log.contains("not launching"), "{launch_log}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #986: the launcher says that the game ran by making the file its caller
/// names, and, after a refusal, that its own alert was shown (`.told`). It
/// makes neither unasked, clears what an earlier run left and won't write
/// through a link.
#[test]
fn v2_launcher_says_whether_the_game_ran() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let marks = tmp.path().join("the marks");
    std::fs::create_dir(&marks).unwrap();
    let mark = marks.join("started");
    let told = marks.join(format!("started{}", macapp::launch::TOLD_SUFFIX));
    let left = || std::fs::read_dir(&marks).unwrap().count();
    let env = gogo::linuxapp::launcher::STARTED_ENV;
    let (shows, fails) = (tmp.path().join("shows"), tmp.path().join("fails"));
    write_exec(&shows, "#!/bin/sh\nexit 0\n");
    write_exec(&fails, "#!/bin/sh\nexit 1\n");
    let elsewhere = tmp.path().join("elsewhere");

    // The game ran, whatever its code; a stale file and a planted link go.
    for code in ["0", "3"] {
        std::fs::write(&told, "stale").unwrap();
        let _ = std::fs::remove_file(&mark);
        std::os::unix::fs::symlink(&elsewhere, &mark).unwrap();
        let out = run_launcher(
            &app,
            &home,
            &[(env, &mark), ("FAKE_WINE_EXIT", std::path::Path::new(code))],
        );
        assert_eq!(out.status.code(), code.parse().ok());
        assert!(mark.symlink_metadata().unwrap().is_file(), "exit {code}");
        assert!(!elsewhere.exists() && !told.exists(), "exit {code}");
    }
    let wine_log = std::fs::read_to_string(tmp.path().join("wine.log")).unwrap();
    assert!(!wine_log.contains("leaked"), "{wine_log}");
    // Not asked: nothing.
    std::fs::remove_file(&mark).unwrap();
    run_launcher(&app, &home, &[]);
    assert_eq!(left(), 0);

    // Refused: only an alert that was shown leaves its file.
    std::fs::remove_dir_all(home.join("games/1207659013/prefix")).unwrap();
    for (dialog, shown) in [(Some(&shows), true), (Some(&fails), false), (None, false)] {
        std::fs::write(&mark, "stale").unwrap();
        let mut vars = vec![(env, mark.as_path())];
        vars.extend(dialog.map(|d| ("GOGO_LAUNCHER_DIALOG", d.as_path())));
        let out = run_launcher(&app, &home, &vars);
        assert_eq!(out.status.code(), Some(1));
        assert!(!mark.exists(), "the game did not run");
        assert_eq!(told.exists(), shown, "{dialog:?}");
    }
    run_launcher(&app, &home, &[("GOGO_LAUNCHER_DIALOG", &shows)]);
    assert_eq!(left(), 0);
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #1183: whatever the umask, nobody else can write to a built bundle, the
/// folder codesign makes included.
#[test]
fn v2_bundle_is_closed_to_other_users_under_an_open_umask() {
    use std::os::unix::fs::PermissionsExt as _;
    fn open_paths(path: &std::path::Path, out: &mut Vec<std::path::PathBuf>) {
        let meta = path.symlink_metadata().unwrap();
        if meta.is_dir() {
            for e in std::fs::read_dir(path).unwrap() {
                open_paths(&e.unwrap().path(), out);
            }
        }
        if !meta.is_symlink() && meta.permissions().mode() & 0o022 != 0 {
            out.push(path.to_path_buf());
        }
    }
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    unsafe { std::env::set_var("GOGO_HOME", tmp.path().join("home")) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    let policy = if cfg!(target_os = "macos") {
        CodesignPolicy::Adhoc
    } else {
        CodesignPolicy::Skip
    };
    let before = rustix::process::umask(rustix::fs::Mode::from_raw_mode(0o002));
    let built = macapp::execute(&plan, policy, &mut |_| {});
    rustix::process::umask(before);
    built.unwrap();
    let mut open = Vec::new();
    open_paths(
        &tmp.path().join("out/Treasure Adventure Game.app"),
        &mut open,
    );
    assert!(open.is_empty(), "{open:?}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #42: SIGTERM to the launcher runs `wineserver -k` against this prefix and
/// SIGKILLs what's left of the game's process group; an unrelated process
/// stays alive.
#[test]
fn v2_launcher_teardown_reaps_its_own_prefix_only() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();

    let mut unrelated = std::process::Command::new("sleep")
        .arg("300")
        .spawn()
        .unwrap();
    let pidfile = tmp.path().join("daemon.pid");
    let mut launcher =
        std::process::Command::new(app.join("Contents/MacOS/Treasure Adventure Game"))
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("FAKE_WINE_HANG", &pidfile)
            .env("GOGO_LAUNCHER_NO_DIALOG", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !pidfile.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let daemon: i32 = std::fs::read_to_string(&pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let alive = |pid: i32| {
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success()
    };
    assert!(alive(daemon));
    std::process::Command::new("kill")
        .args(["-TERM", &launcher.id().to_string()])
        .status()
        .unwrap();
    let status = launcher.wait().unwrap();
    assert_eq!(status.code(), Some(143));
    // The TERM-ignoring child is gone (zombie at most, reaped by init).
    std::thread::sleep(std::time::Duration::from_millis(200));
    let ps = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &daemon.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&ps.stdout);
    assert!(
        stat.trim().is_empty() || stat.contains('Z'),
        "daemon {daemon} still {stat}"
    );
    assert!(
        unrelated.try_wait().unwrap().is_none(),
        "unrelated process untouched"
    );
    unrelated.kill().ok();
    let logged = std::fs::read_to_string(&wine_log).unwrap();
    assert!(logged.contains("wineserver -k"), "{logged}");
    let launch_log =
        std::fs::read_to_string(home.join("Library/Logs/gogo/1207659013/launch.log")).unwrap();
    assert!(launch_log.contains("got SIGTERM"), "{launch_log}");
    assert!(launch_log.contains("reaped (SIGKILL)"), "{launch_log}");
    let run_log =
        std::fs::read_to_string(home.join("Library/Logs/gogo/1207659013/latest.log")).unwrap();
    assert!(run_log.contains("# exit: 143 (SIGTERM)\n"), "{run_log}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// Start the built launcher with a hanging fake game (`FAKE_WINE_HANG`) and
/// return it with the pid of the game's TERM-ignoring child.
fn spawn_hanging_launcher(
    app: &std::path::Path,
    home: &std::path::Path,
    pidfile: &std::path::Path,
    zone: &str,
) -> (std::process::Child, i32) {
    let launcher = std::process::Command::new(app.join("Contents/MacOS/Treasure Adventure Game"))
        .env_clear()
        .env("HOME", home)
        .env("LANG", "fr_FR.UTF-8")
        .env("TZ", zone)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("FAKE_WINE_HANG", pidfile)
        .env("GOGO_LAUNCHER_NO_DIALOG", "1")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while !pidfile.exists() && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    // The record and the watchdog exist once the launcher logs "guard armed"
    // (a SIGKILL before that leaves nothing to tear down).
    let log = home.join("Library/Logs/gogo/1207659013/launch.log");
    while std::time::Instant::now() < deadline
        && !std::fs::read_to_string(&log).is_ok_and(|l| l.contains("guard armed"))
    {
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    std::thread::sleep(std::time::Duration::from_millis(100));
    let pid = std::fs::read_to_string(pidfile)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    (launcher, pid)
}

/// A launcher from before versions recorded its start in its own locale and
/// zone. A newer one of the same game that is stopped still sees it: the
/// record and the shared wineserver stay.
#[test]
fn v2_launcher_teardown_spares_an_older_launchers_game() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();

    let mut old = std::process::Command::new("sleep")
        .arg("300")
        .spawn()
        .unwrap();
    // As the older launcher wrote it, in the environment both were started in: with
    // the spaces ps pads it with.
    let start = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &old.id().to_string()])
        .env_remove("LC_ALL")
        .env("LANG", "fr_FR.UTF-8")
        .env("TZ", "Asia/Tokyo")
        .output()
        .unwrap();
    let live = home.join("games/1207659013/.launchers");
    std::fs::create_dir_all(&live).unwrap();
    let record = live.join(old.id().to_string());
    std::fs::write(
        &record,
        String::from_utf8_lossy(&start.stdout).trim_end_matches('\n'),
    )
    .unwrap();

    let stop = |pidfile: &str| {
        let pidfile = tmp.path().join(pidfile);
        let (mut new, _) = spawn_hanging_launcher(&app, &home, &pidfile, "Asia/Tokyo");
        std::process::Command::new("kill")
            .args(["-TERM", &new.id().to_string()])
            .status()
            .unwrap();
        assert_eq!(new.wait().unwrap().code(), Some(143));
        std::fs::read_to_string(&wine_log)
            .unwrap()
            .contains("wineserver -k")
    };
    let spared = !stop("d1.pid") && record.is_file();
    // Once that one is gone its record is stale.
    old.kill().unwrap();
    old.wait().unwrap();
    assert!(spared, "the older launcher's game needs the wineserver");
    assert!(stop("d2.pid"));
    assert!(!record.exists());
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// Alive and not a zombie.
fn running(pid: i32) -> bool {
    let ps = std::process::Command::new("ps")
        .args(["-o", "stat=", "-p", &pid.to_string()])
        .output()
        .unwrap();
    let stat = String::from_utf8_lossy(&ps.stdout);
    !stat.trim().is_empty() && !stat.contains('Z')
}

/// Processes whose command line mentions `needle`.
fn procs_matching(needle: &str) -> Vec<String> {
    let ps = std::process::Command::new("ps")
        .args(["-A", "-o", "pid=,stat=,command="])
        .output()
        .unwrap();
    String::from_utf8_lossy(&ps.stdout)
        .lines()
        .filter(|l| l.contains(needle) && !l.split_whitespace().nth(1).unwrap_or("").contains('Z'))
        .map(str::to_string)
        .collect()
}

fn wait_until(secs: u64, mut f: impl FnMut() -> bool) -> bool {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < deadline {
        if f() {
            return true;
        }
        std::thread::sleep(std::time::Duration::from_millis(200));
    }
    f()
}

/// #103: a SIGKILLed launcher can't trap, so its watchdog tears down: the
/// prefix's `wineserver -k`, the game's process group, the tees, and the
/// run log's footer; then the watchdog itself is gone.
#[test]
fn v2_launcher_watchdog_tears_down_after_sigkill() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let wine_log = tmp.path().join("wine.log");
    std::fs::write(&wine_log, "").unwrap();
    let logs = home.join("Library/Logs/gogo/1207659013");

    let (mut launcher, daemon) =
        spawn_hanging_launcher(&app, &home, &tmp.path().join("daemon.pid"), "Asia/Tokyo");
    assert!(running(daemon));
    // The launcher runs in another locale and time zone than gogo: its record is still read.
    let game = home.join("games/1207659013");
    #[cfg(target_os = "macos")]
    assert_eq!(macapp::doctor::live_launcher(&game), Some(launcher.id()));
    assert!(game.join(".launchers").is_dir());
    let run_log = logs.join(std::fs::read_link(logs.join("latest.log")).unwrap());
    let tee = format!("tee -a {}", run_log.display());
    assert_eq!(procs_matching(&tee).len(), 2, "two tees while running");
    launcher.kill().unwrap();
    launcher.wait().unwrap();

    let macos = app.join("Contents/MacOS").display().to_string();
    assert!(
        wait_until(20, || !running(daemon)
            && procs_matching(&macos).is_empty()
            && procs_matching(&tee).is_empty()),
        "left: daemon {daemon} running={}, {:?}, {:?}",
        running(daemon),
        procs_matching(&macos),
        procs_matching(&tee)
    );
    let logged = std::fs::read_to_string(&wine_log).unwrap();
    assert!(logged.contains("wineserver -k"), "{logged}");
    let launch_log = std::fs::read_to_string(logs.join("launch.log")).unwrap();
    assert!(launch_log.contains("watchdog: launcher"), "{launch_log}");
    assert!(launch_log.contains("reaped (SIGKILL)"), "{launch_log}");
    assert!(launch_log.contains("watchdog done"), "{launch_log}");
    let run = std::fs::read_to_string(&run_log).unwrap();
    assert!(run.contains("# exit: 137 (launcher killed)\n"), "{run}");
    let live = home.join("games/1207659013/.launchers");
    assert_eq!(std::fs::read_dir(&live).unwrap().count(), 0, "marker gone");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #103: a watchdog whose launcher was killed spares a later launch of the
/// same game: only its own game goes, the shared wineserver stays; a normal
/// exit stops the watchdog without a teardown.
#[test]
fn v2_launcher_watchdog_spares_a_later_launch() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let wine_log = tmp.path().join("wine.log");
    let logs = home.join("Library/Logs/gogo/1207659013");

    // A normal run stops its watchdog: no teardown, nothing left behind.
    std::fs::write(&wine_log, "").unwrap();
    let out = run_launcher(&app, &home, &[]);
    assert!(out.status.success());
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!stderr.contains("Terminated"), "no job notice: {stderr}");
    let macos = app.join("Contents/MacOS").display().to_string();
    assert!(
        procs_matching(&macos).is_empty(),
        "{:?}",
        procs_matching(&macos)
    );
    let launch_log = std::fs::read_to_string(logs.join("launch.log")).unwrap();
    // Every line the watchdog's teardown path writes (see `start_watchdog`
    // and `teardown`): none may appear when the launcher exits normally.
    for teardown_line in ["tearing down", "reaped", "watchdog done"] {
        assert!(
            !launch_log.contains(teardown_line),
            "unexpected teardown ({teardown_line:?}): {launch_log}"
        );
    }
    assert!(
        !std::fs::read_to_string(&wine_log)
            .unwrap()
            .contains("wineserver -k")
    );
    // #220: a game that quits by itself isn't asked to.
    assert!(
        !std::fs::read_to_string(&wine_log)
            .unwrap()
            .contains("--end-session")
    );

    std::fs::write(&wine_log, "").unwrap();
    let (mut first, d1) =
        spawn_hanging_launcher(&app, &home, &tmp.path().join("d1.pid"), "Asia/Tokyo");
    let (mut second, d2) =
        spawn_hanging_launcher(&app, &home, &tmp.path().join("d2.pid"), "America/Lima");
    first.kill().unwrap();
    first.wait().unwrap();
    assert!(wait_until(20, || !running(d1)), "first game {d1} reaped");
    assert!(
        wait_until(10, || std::fs::read_to_string(logs.join("launch.log"))
            .unwrap()
            .contains("watchdog done")),
        "watchdog finished"
    );
    assert!(running(d2), "the later launch's game is untouched");
    assert!(second.try_wait().unwrap().is_none(), "second launcher runs");
    let launch_log = std::fs::read_to_string(logs.join("launch.log")).unwrap();
    assert!(
        launch_log.contains("leaving the prefix's wineserver"),
        "{launch_log}"
    );
    assert!(
        !std::fs::read_to_string(&wine_log)
            .unwrap()
            .contains("wineserver -k")
    );

    // The second one still tears down fully on SIGTERM.
    std::process::Command::new("kill")
        .args(["-TERM", &second.id().to_string()])
        .status()
        .unwrap();
    assert_eq!(second.wait().unwrap().code(), Some(143));
    assert!(wait_until(5, || !running(d2)), "second game {d2} reaped");
    assert!(
        std::fs::read_to_string(&wine_log)
            .unwrap()
            .contains("wineserver -k")
    );
    assert!(
        wait_until(5, || procs_matching(&macos).is_empty()),
        "{:?}",
        procs_matching(&macos)
    );
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// A built bundle whose fake game hangs with a wineserver of its own (#220).
struct CloseRig {
    _guard: std::sync::MutexGuard<'static, ()>,
    tmp: tempfile::TempDir,
    home: std::path::PathBuf,
    app: std::path::PathBuf,
    server: std::path::PathBuf,
}

impl CloseRig {
    fn new() -> Self {
        let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        let home = tmp.path().join("home");
        // SAFETY: env mutation under ENV_LOCK.
        unsafe { std::env::set_var("GOGO_HOME", &home) };
        let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
        let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
        macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
        std::fs::write(tmp.path().join("wine.log"), "").unwrap();
        patient_perl(&tmp.path().join("out/Treasure Adventure Game.app"));
        // A process called `wineserver`. macOS kills a copy of its own binary
        // until it is signed again.
        let server = tmp.path().join("srv/wineserver");
        std::fs::create_dir_all(server.parent().unwrap()).unwrap();
        std::fs::copy("/bin/sleep", &server).unwrap();
        let signed = std::process::Command::new("/usr/bin/codesign")
            .args(["--force", "-s", "-"])
            .arg(&server)
            .output()
            .unwrap();
        assert!(signed.status.success(), "{signed:?}");
        CloseRig {
            app: tmp.path().join("out/Treasure Adventure Game.app"),
            _guard: guard,
            tmp,
            home,
            server,
        }
    }

    /// The launcher, once its game and the watchdog are up.
    fn launch(&self, env: &[(&str, &str)]) -> std::process::Child {
        use std::os::unix::process::CommandExt;
        let child =
            std::process::Command::new(self.app.join("Contents/MacOS/Treasure Adventure Game"))
                .env_clear()
                .env("HOME", &self.home)
                .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
                .env("FAKE_WINE_HANG", self.hang())
                .env("FAKE_WINESERVER", &self.server)
                .env("GOGO_LAUNCHER_STARTED", self.mark())
                .env("GOGO_LAUNCHER_NO_DIALOG", "1")
                .envs(env.iter().copied())
                // A group of its own, as a shell gives it.
                .process_group(0)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap();
        assert!(
            wait_until(10, || self.hang().exists()
                && self.launch_log().contains("guard armed")),
            "{}",
            self.launch_log()
        );
        // Its pid is written before the subshell has become `wineserver`, the
        // name the launcher looks for.
        assert!(wait_until(10, || {
            let ps = std::process::Command::new("ps")
                .args(["-o", "comm=", "-p", &self.server_pid().to_string()])
                .output()
                .unwrap();
            let comm = String::from_utf8_lossy(&ps.stdout);
            comm.trim().ends_with("wineserver")
        }));
        child
    }

    fn hang(&self) -> std::path::PathBuf {
        self.tmp.path().join("daemon.pid")
    }

    fn mark(&self) -> std::path::PathBuf {
        self.tmp.path().join("started")
    }

    fn pid_in(path: &std::path::Path) -> i32 {
        let pid = std::fs::read_to_string(path).unwrap();
        pid.trim().parse().unwrap()
    }

    fn server_pid(&self) -> i32 {
        Self::pid_in(&self.server.with_extension("pid"))
    }

    fn game_pid(&self) -> i32 {
        Self::pid_in(&self.hang())
    }

    fn launch_log(&self) -> String {
        std::fs::read_to_string(self.home.join("Library/Logs/gogo/1207659013/launch.log"))
            .unwrap_or_default()
    }

    fn wine_log(&self) -> String {
        std::fs::read_to_string(self.tmp.path().join("wine.log")).unwrap()
    }

    fn asked(&self) -> bool {
        self.wine_log().contains("CLOSEENV:")
    }

    /// What every signalled run ends with, whatever became of the request.
    fn assert_ended(&self, mut launcher: std::process::Child, sig: &str, code: i32) {
        assert_eq!(launcher.wait().unwrap().code(), Some(code));
        assert!(wait_until(5, || !running(self.game_pid())), "the game");
        let log = self.launch_log();
        assert!(log.contains(&format!("got SIG{sig}\n")), "{log}");
        assert!(log.contains("teardown done"), "{log}");
        let run = self.home.join("Library/Logs/gogo/1207659013/latest.log");
        let run = std::fs::read_to_string(run).unwrap();
        assert!(
            run.contains(&format!("# exit: {code} (SIG{sig})\n")),
            "{run}"
        );
        assert!(!self.mark().exists(), "a stopped game leaves no mark");
        let live = self.home.join("games/1207659013/.launchers");
        let own = live.join(launcher.id().to_string());
        assert!(!own.exists(), "the launcher's record");
        let macos = self.app.join("Contents/MacOS").display().to_string();
        assert!(
            wait_until(5, || procs_matching(&macos).is_empty()),
            "{:?}",
            procs_matching(&macos)
        );
    }
}

impl Drop for CloseRig {
    fn drop(&mut self) {
        // Nothing outlives a failed test.
        for file in ["pid", "asker"] {
            if let Ok(pid) = std::fs::read_to_string(self.server.with_extension(file)) {
                send("KILL", pid.trim());
            }
        }
        if let Ok(group) = std::fs::read_to_string(self.tmp.path().join("daemon.pid.group")) {
            send("KILL", &format!("-{}", group.trim()));
        }
        unsafe { std::env::remove_var("GOGO_HOME") };
    }
}

/// Change the launcher's script in `app`: what can't be faked from outside.
fn patch_launcher(app: &std::path::Path, from: &str, to: &str) {
    let path = app.join("Contents/MacOS/Treasure Adventure Game");
    let script = std::fs::read_to_string(&path).unwrap();
    assert_eq!(script.matches(from).count(), 1, "{from}");
    std::fs::write(&path, script.replace(from, to)).unwrap();
}

/// The launcher in `app` waits longer for its clock (#1065): on a busy machine a
/// reading may take more than its 1 s.
fn patient_perl(app: &std::path::Path) {
    patch_launcher(app, "alarm 1 }", "alarm 60 }");
}

fn send(sig: &str, pid: &str) {
    std::process::Command::new("kill")
        .args([&format!("-{sig}"), "--", pid])
        .stderr(std::process::Stdio::null())
        .status()
        .unwrap();
}

/// #220: a signalled launcher asks the game to close, with the game's own Wine
/// and environment, and a game that does isn't torn down by force. One started by
/// a launcher exe that has exited is asked too. The one difference: the request
/// has no Mac driver, so that Wine's "End Task" dialog doesn't cover the game.
#[test]
fn v2_launcher_asks_the_game_to_close_first() {
    for leaves in [false, true] {
        let rig = CloseRig::new();
        let mut env = vec![("FAKE_CLOSE", "works"), ("GOGO_CLOSE_GRACE_SECS", "x")];
        if leaves {
            env.push(("FAKE_WINE_LEAVES", "1"));
            env.push(("WINEDLLOVERRIDES", "dinput8=n,b"));
        }
        let launcher = rig.launch(&env);
        if leaves {
            assert!(wait_until(5, || rig.launch_log().contains("wine exited 0")));
        }
        let t0 = std::time::Instant::now();
        send("TERM", &launcher.id().to_string());
        rig.assert_ended(launcher, "TERM", 143);
        assert!(t0.elapsed().as_secs() < 9, "{:?}", t0.elapsed());
        let log = rig.launch_log();
        // A grace that isn't a number is the default.
        assert!(
            log.contains("asked the game to close (wineboot --end-session, 10s)"),
            "{log}"
        );
        assert!(log.contains("closed by itself after "), "{log}");
        assert!(!log.contains("reaped"), "{log}");
        let wine = rig.wine_log();
        let env_of = |tag: &str| {
            let mut lines = wine.lines().filter_map(|l| l.strip_prefix(tag));
            let line = lines.next().map(str::to_string);
            assert!(line.is_some() && lines.next().is_none(), "{tag} {wine}");
            line.unwrap()
        };
        let game = env_of("GAMEENV:");
        let want = match game.strip_suffix(" unset") {
            Some(rest) => format!("{rest} WINEDLLOVERRIDES=winemac.drv="),
            None => format!("{game};winemac.drv="),
        };
        assert_eq!(game.ends_with(" unset"), !leaves, "both cases: {game}");
        assert!(!game.contains("winemac"), "{game}");
        assert_eq!(env_of("CLOSEENV:"), want);
    }
}

/// #220: a game that ignores the request, or a request that hangs, holds the
/// launcher for the grace only.
#[test]
fn v2_launcher_tears_down_a_game_that_does_not_close() {
    for (mode, sig, code) in [("ignored", "TERM", 143), ("hang", "HUP", 129)] {
        let rig = CloseRig::new();
        let launcher = rig.launch(&[("FAKE_CLOSE", mode), ("GOGO_CLOSE_GRACE_SECS", "04")]);
        let t0 = std::time::Instant::now();
        send(sig, &launcher.id().to_string());
        rig.assert_ended(launcher, sig, code);
        assert!(t0.elapsed().as_secs() >= 3, "{mode}: {:?}", t0.elapsed());
        assert!(rig.asked(), "{mode}");
        assert!(!running(rig.server_pid()), "{mode}: the wineserver");
        let log = rig.launch_log();
        assert!(log.contains("didn't close in 4s: TERM"), "{mode}: {log}");
        assert!(log.contains("reaped (SIGKILL)"), "{mode}: {log}");
        if mode == "hang" {
            let asker = CloseRig::pid_in(&rig.server.with_extension("asker"));
            assert!(!running(asker), "the request {asker}");
        }
    }
}

/// #220: a second TERM or INT ends the wait at once, also after a HUP. The exit
/// code stays the first signal's.
#[test]
fn v2_launcher_second_signal_ends_the_close_wait() {
    for (first, second, code) in [
        ("TERM", "TERM", 143),
        ("INT", "INT", 130),
        ("HUP", "TERM", 129),
        ("HUP", "INT", 129),
        ("TERM", "INT", 143),
        ("INT", "TERM", 130),
    ] {
        let rig = CloseRig::new();
        let launcher = rig.launch(&[("GOGO_CLOSE_GRACE_SECS", "30")]);
        let pid = launcher.id().to_string();
        send(first, &pid);
        assert!(wait_until(10, || rig.asked()), "{first}+{second}");
        // Further HUPs change nothing: neither the wait nor what ends it.
        for _ in 0..2 {
            send("HUP", &pid);
            std::thread::sleep(std::time::Duration::from_millis(700));
        }
        assert!(
            !rig.launch_log().contains("not waiting"),
            "{first}+HUP: {}",
            rig.launch_log()
        );
        let t0 = std::time::Instant::now();
        send(second, &pid);
        rig.assert_ended(launcher, first, code);
        assert!(
            t0.elapsed().as_secs() < 15,
            "{first}+{second}: {:?}",
            t0.elapsed()
        );
        let log = rig.launch_log();
        assert!(log.contains("not waiting for the game to close"), "{log}");
        assert!(!log.contains("didn't close in"), "{log}");
        assert!(!running(rig.server_pid()), "{first}+{second}");
    }
}

/// #220: a terminal that closes can send HUP several times, after another signal
/// too, and to the launcher's whole process group with all it runs: the game is
/// still asked and gets its time, and the launcher doesn't take it for gone. The
/// game is in a group of its own.
#[test]
fn v2_launcher_further_hups_do_not_end_the_close_wait() {
    for (first, code, leaves) in [
        ("HUP", 129, false),
        ("HUP", 129, true),
        ("TERM", 143, false),
        ("INT", 130, false),
    ] {
        let rig = CloseRig::new();
        let mut env = vec![("FAKE_CLOSE", "slow"), ("GOGO_CLOSE_GRACE_SECS", "30")];
        if leaves {
            env.push(("FAKE_WINE_LEAVES", "1"));
        }
        let mut launcher = rig.launch(&env);
        if leaves {
            assert!(wait_until(5, || rig.launch_log().contains("wine exited 0")));
        }
        let what = format!("{first}, leaves: {leaves}");
        send(first, &launcher.id().to_string());
        // Of two signals that come at once, bash takes the lower number first.
        if first != "HUP" {
            let got = format!("got SIG{first}\n");
            assert!(wait_until(10, || rig.launch_log().contains(&got)), "{what}");
        }
        // Until the request is done: the game takes 2 s to close.
        let group = rustix::process::Pid::from_child(&launcher);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(25);
        let mut hups = 0;
        while launcher.try_wait().unwrap().is_none() && std::time::Instant::now() < deadline {
            let _ = rustix::process::kill_process_group(group, rustix::process::Signal::HUP);
            if !rig.asked() {
                assert!(
                    running(rig.game_pid()),
                    "{what}: the game survives the HUPs"
                );
            }
            hups += 1;
            std::thread::sleep(std::time::Duration::from_millis(3));
        }
        assert!(hups > 20, "{what}: {hups}");
        rig.assert_ended(launcher, first, code);
        let log = rig.launch_log();
        assert!(rig.asked(), "{what}: {log}");
        assert!(log.contains("closed by itself after "), "{what}: {log}");
        assert!(!log.contains("reaped"), "{what}: {log}");
    }
}

/// #220: no request with a grace of 0, or without a wineserver, which Wine would
/// start; the teardown is the same.
#[test]
fn v2_launcher_does_not_ask_without_a_grace_or_a_wineserver() {
    for (grace, server) in [("0", true), ("30", false)] {
        let rig = CloseRig::new();
        let launcher = rig.launch(&[("FAKE_CLOSE", "works"), ("GOGO_CLOSE_GRACE_SECS", grace)]);
        if !server {
            send("KILL", &rig.server_pid().to_string());
            assert!(wait_until(5, || !running(rig.server_pid())));
        }
        let t0 = std::time::Instant::now();
        send("TERM", &launcher.id().to_string());
        rig.assert_ended(launcher, "TERM", 143);
        assert!(t0.elapsed().as_secs() < 15, "{:?}", t0.elapsed());
        assert!(!rig.asked(), "{}", rig.wine_log());
        assert_eq!(
            rig.launch_log().contains("no wineserver of this prefix"),
            !server
        );
    }
}

/// #220: the request goes to every window of the prefix, so it isn't sent while
/// another launcher of the game runs, one from before versions included (its
/// record is in its own locale and zone).
#[test]
fn v2_launcher_does_not_ask_beside_another_launch() {
    let rig = CloseRig::new();
    let env = [("LANG", "fr_FR.UTF-8"), ("TZ", "Asia/Tokyo")];
    let mut old = std::process::Command::new("sleep")
        .arg("300")
        .spawn()
        .unwrap();
    let start = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &old.id().to_string()])
        .env_remove("LC_ALL")
        .envs(env)
        .output()
        .unwrap();
    let live = rig.home.join("games/1207659013/.launchers");
    std::fs::create_dir_all(&live).unwrap();
    std::fs::write(
        live.join(old.id().to_string()),
        String::from_utf8_lossy(&start.stdout).trim_end_matches('\n'),
    )
    .unwrap();

    let launcher = rig.launch(&[env[0], env[1], ("FAKE_CLOSE", "works")]);
    send("TERM", &launcher.id().to_string());
    let other = old.id();
    let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        rig.assert_ended(launcher, "TERM", 143)
    }));
    old.kill().unwrap();
    old.wait().unwrap();
    ended.unwrap();
    assert!(!rig.asked(), "{}", rig.wine_log());
    assert!(running(rig.server_pid()), "the other game's wineserver");
    let log = rig.launch_log();
    assert!(
        log.contains(&format!(
            "launcher {other} of this game is running: not asking"
        )),
        "{log}"
    );
}

/// #220: the watchdog guards the wait too: a launcher killed while the game is
/// asked to close leaves nothing behind.
#[test]
fn v2_launcher_killed_during_the_close_wait_is_torn_down() {
    let rig = CloseRig::new();
    let mut launcher = rig.launch(&[("GOGO_CLOSE_GRACE_SECS", "60")]);
    send("TERM", &launcher.id().to_string());
    assert!(wait_until(10, || rig.asked()));
    launcher.kill().unwrap();
    launcher.wait().unwrap();
    assert!(
        wait_until(20, || rig.launch_log().contains("watchdog done")),
        "{}",
        rig.launch_log()
    );
    assert!(!running(rig.game_pid()) && !running(rig.server_pid()));
}

impl CloseRig {
    fn sessions_file(&self) -> std::path::PathBuf {
        self.home.join("Library/Logs/gogo/1207659013/sessions")
    }

    /// The play session records so far, as fields.
    fn records(&self) -> Vec<Vec<String>> {
        std::fs::read_to_string(self.sessions_file())
            .unwrap_or_default()
            .lines()
            .filter(|l| !l.is_empty())
            .map(|l| l.split(' ').map(String::from).collect())
            .collect()
    }

    /// One session: its start, and one end that is `end` (`E` with a reading, or `X`).
    fn assert_one_session(&self, end: &str) {
        let r = self.records();
        assert_eq!(r.len(), 2, "{r:?}\n{}", self.launch_log());
        assert_eq!((r[0][0].as_str(), r[1][0].as_str()), ("S", end), "{r:?}");
        assert_eq!(r[0][1], r[1][1], "{r:?}");
        if end == "E" {
            let secs = |f: &str| f.strip_prefix("mono:").unwrap().parse::<u64>().unwrap();
            assert!(secs(&r[1][2]) >= secs(&r[0][6]), "{r:?}");
        }
    }

    /// gogo's reader, on this rig's files.
    fn reader(&self) -> gogo::state::sessions::Sessions {
        gogo::state::sessions::Sessions::at(
            self.home.join("sessions.json"),
            self.home.join("Library/Logs/gogo"),
            self.home.join("games"),
        )
    }

    fn patch(&self, from: &str, to: &str) {
        patch_launcher(&self.app, from, to);
    }

    /// From when the returned file exists, perl hangs before it has read the clock, and
    /// has the launcher's own 1 s.
    fn hang_perl(&self) -> std::path::PathBuf {
        let flag = self.tmp.path().join("hang-perl");
        self.patch(
            "use Time::HiRes; ",
            &format!("use Time::HiRes; sleep 60 if -e \"{}\"; ", flag.display()),
        );
        self.patch(
            "alarm 60 }",
            &format!("alarm(-e \"{}\" ? 1 : 60) }}", flag.display()),
        );
        flag
    }

    /// A run that ends by itself.
    fn run(&self) {
        let out = run_launcher(&self.app, &self.home, &[]);
        assert!(out.status.success(), "{out:?}");
        assert!(self.wine_log().contains("GAMEENV:"), "the game ran");
    }
}

/// #1065: a run is recorded as on Linux (design 18 §7.3), and gogo reads it.
#[test]
fn v2_launcher_records_a_play_session() {
    use std::os::unix::fs::PermissionsExt;
    let rig = CloseRig::new();
    std::fs::write(rig.home.join("account-id"), "42\n").unwrap();
    // perl's own variables don't reach it.
    let out = run_launcher(
        &rig.app,
        &rig.home,
        &[
            ("PERL5OPT", std::path::Path::new("-Mno::such::module")),
            ("PERL5LIB", std::path::Path::new("/nowhere")),
        ],
    );
    assert!(out.status.success());
    rig.assert_one_session("E");
    let start = rig.records().remove(0);
    let id = std::fs::read_to_string(rig.home.join("games/1207659013/.install-id")).unwrap();
    let (wall, pid) = (&start[2], &start[3]);
    assert_eq!(start[1], format!("{}-{wall}-{pid}", id.trim()));
    assert_eq!(start.len(), 8, "{start:?}");
    // `Sat_Dec_26_17:59:23_2026`, a day under 10 with two `_` before it.
    assert_eq!(start[4].trim_end_matches('_').len(), 24, "{start:?}");
    assert_eq!((start[5].as_str(), start[7].as_str()), ("42", "-"));
    let mode = rig.sessions_file().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);

    // The clock is the one that stops in sleep.
    let secs: i64 = start[6].strip_prefix("mono:").unwrap().parse().unwrap();
    let raw = std::process::Command::new("/usr/bin/python3")
        .args([
            "-c",
            "import time; print(int(time.clock_gettime(time.CLOCK_UPTIME_RAW)))",
        ])
        .output()
        .unwrap();
    if raw.status.success() {
        let now: i64 = String::from_utf8_lossy(&raw.stdout).trim().parse().unwrap();
        assert!((0..60).contains(&(now - secs)), "{secs} {now}");
    }

    // The same record of an hour that ended just now.
    let from = wall.parse::<i64>().unwrap() - 3600;
    let text = std::fs::read_to_string(rig.sessions_file()).unwrap();
    let text = text.replace(wall.as_str(), &from.to_string());
    let end = text.rfind("mono:").unwrap();
    std::fs::write(
        rig.sessions_file(),
        format!("{}mono:{}\n", &text[..end], secs + 3600),
    )
    .unwrap();
    use gogo::state::sessions::{Signed, Skip, State};
    let reader = rig.reader();
    // Reporting is on, and still it isn't kept to be sent.
    assert_eq!(reader.ingest(Signed::In(7), true).unwrap().new, 1);
    let kept = reader.all().into_values().next().unwrap();
    assert_eq!((kept.secs, kept.account), (3600, Some(42)));
    assert_eq!(kept.state, State::Skipped(Skip::ReportingOff));
}

/// #1065: however a run is ended, its session has one end.
#[test]
fn v2_launcher_ends_a_play_session_once() {
    for (sig, code, close) in [
        ("TERM", 143, "works"),
        ("INT", 130, "works"),
        ("HUP", 129, "works"),
        ("TERM", 143, "ignored"),
    ] {
        let rig = CloseRig::new();
        let launcher = rig.launch(&[("FAKE_CLOSE", close), ("GOGO_CLOSE_GRACE_SECS", "2")]);
        assert_eq!(rig.records().len(), 1, "{:?}", rig.records());
        send(sig, &launcher.id().to_string());
        rig.assert_ended(launcher, sig, code);
        rig.assert_one_session("E");
    }
}

/// #1065: a launcher exe that hands over to the game: the session goes on until the
/// prefix is idle.
#[test]
fn v2_launcher_records_past_a_launcher_exe() {
    let rig = CloseRig::new();
    let mut launcher = rig.launch(&[("FAKE_WINE_LEAVES", "1")]);
    assert!(wait_until(5, || rig.launch_log().contains("wine exited 0")));
    std::thread::sleep(std::time::Duration::from_millis(1500));
    assert_eq!(rig.records().len(), 1, "{:?}", rig.records());
    send("KILL", &rig.server_pid().to_string());
    assert_eq!(launcher.wait().unwrap().code(), Some(0));
    rig.assert_one_session("E");
    send("KILL", &rig.game_pid().to_string());
}

/// #1065: a game being played is not taken for one whose launcher crashed, and the
/// watchdog ends the session of a killed launcher.
#[test]
fn v2_launcher_play_session_while_it_runs_and_after_a_kill() {
    use gogo::state::sessions::Signed;
    let rig = CloseRig::new();
    let mut launcher = rig.launch(&[]);
    let found = rig.reader().ingest(Signed::In(7), false).unwrap();
    assert_eq!((found.live, found.open, found.new), (1, 1, 0), "{found:?}");
    launcher.kill().unwrap();
    launcher.wait().unwrap();
    assert!(
        wait_until(20, || rig.launch_log().contains("watchdog done")),
        "{}",
        rig.launch_log()
    );
    rig.assert_one_session("E");
    let found = rig.reader().ingest(Signed::In(7), false).unwrap();
    assert_eq!((found.live, found.open), (0, 0), "{found:?}");
}

/// #1065: two launchers of one game at once each record their own session; gogo counts
/// one of two that overlap (`state::sessions`).
#[test]
fn v2_launcher_two_at_once_record_a_session_each() {
    let rig = CloseRig::new();
    let mut first = rig.launch(&[("GOGO_CLOSE_GRACE_SECS", "0")]);
    rig.run();
    send("TERM", &first.id().to_string());
    assert_eq!(first.wait().unwrap().code(), Some(143));
    let r = rig.records();
    let kinds: Vec<&str> = r.iter().map(|f| f[0].as_str()).collect();
    assert_eq!(kinds, ["S", "S", "E", "E"], "{r:?}");
    assert_ne!(r[0][1], r[1][1]);
    assert_eq!((&r[2][1], &r[3][1]), (&r[1][1], &r[0][1]), "{r:?}");
}

/// #1065: a launcher stopped before it started the game says that it never ran.
#[test]
fn v2_launcher_stopped_before_the_game_records_no_play() {
    let rig = CloseRig::new();
    rig.patch("\nrecord_start\n", "\nrecord_start\nsleep 2\n");
    let launcher =
        std::process::Command::new(rig.app.join("Contents/MacOS/Treasure Adventure Game"))
            .env_clear()
            .env("HOME", &rig.home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("GOGO_LAUNCHER_NO_DIALOG", "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    let mut launcher = launcher.unwrap();
    assert!(wait_until(10, || rig.records().len() == 1));
    send("TERM", &launcher.id().to_string());
    assert_eq!(launcher.wait().unwrap().code(), Some(143));
    rig.assert_one_session("X");
    assert!(!rig.wine_log().contains("GAMEENV:"), "{}", rig.wine_log());
}

/// #1065: a perl that hangs or isn't there costs the record, never the game's start.
#[test]
fn v2_launcher_starts_the_game_without_a_clock() {
    for missing in [true, false] {
        let rig = CloseRig::new();
        if missing {
            rig.patch("/usr/bin/perl -e 'BEGIN", "/usr/bin/no-such-perl -e 'BEGIN");
        } else {
            std::fs::write(rig.hang_perl(), "").unwrap();
        }
        let t0 = std::time::Instant::now();
        rig.run();
        assert!(t0.elapsed().as_secs() < 15, "{:?}", t0.elapsed());
        assert!(rig.records().is_empty(), "{:?}", rig.records());
        let log = rig.launch_log();
        assert!(log.contains("perl gave no clock reading"), "{log}");
        assert!(log.contains("no clock: this run is not recorded"), "{log}");
    }
}

/// #1065: nor does it cost the teardown, and a second signal still ends the wait
/// (#220). The end has no reading, so gogo doesn't count the session.
#[test]
fn v2_launcher_tears_down_without_a_clock() {
    let rig = CloseRig::new();
    let hang = rig.hang_perl();
    let launcher = rig.launch(&[("GOGO_CLOSE_GRACE_SECS", "60")]);
    std::fs::write(&hang, "").unwrap();
    let pid = launcher.id().to_string();
    send("TERM", &pid);
    assert!(wait_until(10, || rig.asked()));
    let t0 = std::time::Instant::now();
    send("HUP", &format!("-{pid}"));
    send("INT", &pid);
    rig.assert_ended(launcher, "TERM", 143);
    assert!(t0.elapsed().as_secs() < 15, "{:?}", t0.elapsed());
    assert!(!running(rig.server_pid()));
    let r = rig.records();
    assert_eq!(r.len(), 2, "{r:?}");
    assert_eq!((r[1][0].as_str(), r[1][2].as_str()), ("E", "-"), "{r:?}");
}

/// #1065: what can't be recorded is said in `launch.log`, and the game runs. A refused
/// launch records nothing.
#[test]
fn v2_launcher_runs_the_game_when_it_cannot_record() {
    use std::os::unix::fs::PermissionsExt;
    let rig = CloseRig::new();
    let file = rig.sessions_file();
    std::fs::create_dir_all(&file).unwrap();
    rig.run();
    assert!(
        rig.launch_log()
            .contains("sessions is not a file: this run is not recorded")
    );
    std::fs::remove_dir(&file).unwrap();

    let made = std::process::Command::new("mkfifo").arg(&file).status();
    assert!(made.unwrap().success());
    rig.run();
    std::fs::remove_file(&file).unwrap();

    std::fs::write(&file, "").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o400)).unwrap();
    rig.run();
    assert!(
        rig.launch_log().contains("could not write"),
        "{}",
        rig.launch_log()
    );
    assert!(rig.records().is_empty());
    std::fs::remove_file(&file).unwrap();

    let id = rig.home.join("games/1207659013/.install-id");
    std::fs::remove_file(&id).unwrap();
    rig.run();
    assert!(
        rig.launch_log().contains("no install id in "),
        "{}",
        rig.launch_log()
    );
    assert!(!file.exists());

    // Setup gives it one, and a later setup or a rebuild keeps it.
    macapp::setup::setup("1207659013", None).unwrap();
    let first = std::fs::read_to_string(&id).unwrap();
    macapp::setup::setup("1207659013", None).unwrap();
    let opts = v2_opts(rig.tmp.path(), &rig.tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    assert_eq!(std::fs::read_to_string(&id).unwrap(), first);

    std::fs::remove_file(rig.tmp.path().join("runtime/bin/wine")).unwrap();
    assert!(!run_launcher(&rig.app, &rig.home, &[]).status.success());
    assert!(!file.exists(), "{:?}", rig.records());
}

/// #77: each launcher run writes `<ts>-<pid>.log` under the game's log dir
/// (header, Wine's output, exit code and duration), `latest.log` points at
/// it, and only the newest 10 run logs are kept.
#[test]
fn v2_launcher_writes_a_rotated_run_log() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    let logs = home.join("Library/Logs/gogo/1207659013");
    // Twelve older runs: after this one, the oldest three are gone.
    std::fs::create_dir_all(&logs).unwrap();
    for i in 0..12 {
        std::fs::write(logs.join(format!("20000101-0000{i:02}-1.log")), "old").unwrap();
    }

    let out = run_launcher(
        &app,
        &home,
        &[("FAKE_WINE_EXIT", std::path::Path::new("3"))],
    );
    assert_eq!(out.status.code(), Some(3));
    // Teed: the launcher's own streams still carry Wine's output.
    assert!(String::from_utf8_lossy(&out.stdout).contains("fake-wine stdout line"));
    assert!(String::from_utf8_lossy(&out.stderr).contains("fake-wine stderr line"));

    let mut runs: Vec<String> = std::fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.as_bytes()[0].is_ascii_digit() && n.ends_with(".log"))
        .collect();
    runs.sort();
    assert_eq!(runs.len(), 10, "{runs:?}");
    assert_eq!(runs[0], "20000101-000003-1.log", "{runs:?}");
    let newest = runs.last().unwrap();
    assert_eq!(
        std::fs::read_link(logs.join("latest.log")).unwrap(),
        std::path::Path::new(newest)
    );
    let log = std::fs::read_to_string(logs.join(newest)).unwrap();
    for want in [
        "# gogo run log: Treasure Adventure Game (1207659013)\n",
        "# runtime: path:",
        "# renderer: ",
        "# verbs: ",
        "# stamp: ",
        "# macos: ",
        "# exe: C:\\GOG\\Treasure Adventure Game\\Game.exe\n",
        "fake-wine stdout line\n",
        "fake-wine stderr line\n",
        "# exit: 3\n",
        "# duration: ",
    ] {
        assert!(log.contains(want), "{want:?} in:\n{log}");
    }
    let stamp = macapp::launch::stamp(
        &std::fs::read(app.join("Contents/Resources/gogo-launch.toml")).unwrap(),
        None,
    );
    assert!(log.contains(&format!("# stamp: {stamp}\n")), "{log}");
    // The footer comes after everything Wine wrote.
    assert!(log.find("# exit: 3").unwrap() > log.find("fake-wine stderr line").unwrap());
    let launch_log = std::fs::read_to_string(logs.join("launch.log")).unwrap();
    assert!(launch_log.contains(newest.as_str()), "{launch_log}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

fn write_exec(path: &std::path::Path, script: &str) {
    std::fs::write(path, script).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
}

/// #78: a game that quits after 1 s gets the early-exit dialog; "Try next
/// renderer" writes L4 through gogo and relaunches, the relaunch runs setup
/// on the stale stamp and Wine starts on the new renderer; with nothing left
/// to try, the dialog offers Close, and "Copy report" puts the report on the
/// clipboard.
#[test]
fn v2_early_exit_dialog_tries_the_next_renderer() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    // A fake gogo: `next-renderer` answers wined3d until L4 names it, then
    // runs out; `setup` applies L4's renderer and restamps, like the real one.
    let gogo = tmp.path().join("fake-gogo");
    let calls = tmp.path().join("gogo-calls.log");
    write_exec(
        &gogo,
        &format!(
            r#"#!/bin/bash
echo "$*" >> "{calls}"
l4="{home}/compat/$3.toml"
g="{home}/games/$3"
case "$2" in
  next-renderer)
    if grep -q wined3d "$l4" 2>/dev/null; then echo "gogo: $3: no more renderers" >&2; exit 1; fi
    [ "${{4:-}}" = --dry-run ] || {{ mkdir -p "{home}/compat"; printf '[platforms.{os}]\nrenderer = "wined3d"\n' > "$l4"; }}
    echo wined3d;;
  setup)
    new="$(cat "$5/Contents/Resources/gogo-launch.toml" "$l4" 2>/dev/null | /usr/bin/shasum -a 256)"
    grep -v -e '^STAMP=' -e '^RENDERER=' "$g/launch.conf" > "$g/launch.conf.new"
    echo "RENDERER='wined3d'" >> "$g/launch.conf.new"
    echo "STAMP='${{new%% *}}'" >> "$g/launch.conf.new"
    mv "$g/launch.conf.new" "$g/launch.conf";;
esac
"#,
            calls = calls.display(),
            home = home.display(),
            os = macapp::compat::Os::current().key(),
        ),
    );
    // The dialog stub: records each dialog, answers from a script of choices.
    let dialogs = tmp.path().join("dialogs.log");
    let answers = tmp.path().join("answers");
    std::fs::write(&answers, "Try next renderer\nCopy report\n").unwrap();
    let dialog = tmp.path().join("dialog");
    write_exec(
        &dialog,
        &format!(
            r#"#!/bin/bash
{{ printf '%s\n' "$@"; echo ===; }} >> "{dialogs}"
head -1 "{answers}"
sed -i.bak 1d "{answers}"
"#,
            dialogs = dialogs.display(),
            answers = answers.display()
        ),
    );
    // pbcopy on PATH: the clipboard is a file.
    let bin = tmp.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let clipboard = tmp.path().join("clipboard");
    write_exec(
        &bin.join("pbcopy"),
        &format!("#!/bin/sh\ncat > \"{}\"\n", clipboard.display()),
    );
    let opts = v2_opts(tmp.path(), &gogo);
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let app = tmp.path().join("out/Treasure Adventure Game.app");
    // As if the build's setup had applied DXMT (no download in a test).
    let g = home.join("games/1207659013");
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    let conf: String = conf
        .lines()
        .map(|l| {
            if l.starts_with("RENDERER=") {
                "RENDERER='dxmt/v0.80'"
            } else {
                l
            }
        })
        .map(|l| format!("{l}\n"))
        .collect();
    std::fs::write(g.join("launch.conf"), conf).unwrap();
    patient_perl(&app);

    let path = format!("{}:/usr/bin:/bin:/usr/sbin:/sbin", bin.display());
    let mark = tmp.path().join("started");
    let out = run_launcher(
        &app,
        &home,
        &[
            ("FAKE_WINE_EXIT", std::path::Path::new("1")),
            ("FAKE_WINE_SLEEP", std::path::Path::new("1")),
            ("GOGO_LAUNCHER_DIALOG", &dialog),
            ("PATH", std::path::Path::new(&path)),
            (gogo::linuxapp::launcher::STARTED_ENV, &mark),
        ],
    );
    assert_eq!(out.status.code(), Some(1));
    // The relaunch cleared the first run's mark and made its own (#986).
    assert!(mark.is_file());

    // Under the same pid, and still a session each (#1065).
    let sessions = home.join("Library/Logs/gogo/1207659013/sessions");
    let sessions = std::fs::read_to_string(sessions).unwrap();
    let records: Vec<(&str, &str)> = sessions
        .lines()
        .filter(|l| !l.is_empty())
        .map(|l| (&l[..1], l.split(' ').nth(1).unwrap()))
        .collect();
    let [(s1, a), (e1, b), (s2, c), (e2, d)] = records[..] else {
        panic!("{sessions}");
    };
    assert_eq!([s1, e1, s2, e2], ["S", "E", "S", "E"], "{sessions}");
    assert!(a == b && c == d && a != c, "{sessions}");

    // L4 now names the next renderer, written by gogo.
    let l4 = std::fs::read_to_string(home.join("compat/1207659013.toml")).unwrap();
    assert_eq!(l4, on_this_os("renderer = \"wined3d\"\n"));
    let calls = std::fs::read_to_string(&calls).unwrap();
    let calls: Vec<&str> = calls.lines().collect();
    assert_eq!(
        calls,
        [
            "mac-app next-renderer 1207659013 --dry-run",
            "mac-app next-renderer 1207659013",
            &format!("mac-app setup 1207659013 --bundle {}", app.display()),
            "mac-app next-renderer 1207659013 --dry-run",
        ]
    );
    // Two dialogs: the first offers the switch, the second has nothing left.
    let dialogs = std::fs::read_to_string(&dialogs).unwrap();
    let shown: Vec<&str> = dialogs.split("===\n").filter(|d| !d.is_empty()).collect();
    assert_eq!(shown.len(), 2, "{dialogs}");
    assert!(
        shown[0].starts_with("Treasure Adventure Game\n"),
        "{}",
        shown[0]
    );
    assert!(
        shown[0].contains("exit code 1) on the dxmt/v0.80 renderer"),
        "{}",
        shown[0]
    );
    assert!(shown[0].contains("fake-wine stderr line"), "{}", shown[0]);
    assert!(shown[0].contains("switches to wined3d"), "{}", shown[0]);
    assert!(
        shown[0].ends_with("Copy report\nOpen log\nTry next renderer\n"),
        "{}",
        shown[0]
    );
    assert!(shown[1].contains("on the wined3d renderer"), "{}", shown[1]);
    assert!(shown[1].contains("no more renderers"), "{}", shown[1]);
    assert!(
        shown[1].ends_with("Copy report\nOpen log\nClose\n"),
        "{}",
        shown[1]
    );

    // The relaunch ran Wine on the new renderer, in a run log of its own.
    let logs = home.join("Library/Logs/gogo/1207659013");
    let mut runs: Vec<String> = std::fs::read_dir(&logs)
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.as_bytes()[0].is_ascii_digit())
        .collect();
    runs.sort();
    assert_eq!(runs.len(), 2, "{runs:?}");
    let first = std::fs::read_to_string(logs.join(&runs[0])).unwrap();
    let second = std::fs::read_to_string(logs.join(&runs[1])).unwrap();
    assert!(first.contains("# renderer: dxmt/v0.80\n"), "{first}");
    assert!(second.contains("# renderer: wined3d\n"), "{second}");
    assert!(second.contains("# exit: 1\n"), "{second}");

    // Copy report: identity, config, macOS and the log tail; no home paths.
    let report = std::fs::read_to_string(&clipboard).unwrap();
    for want in [
        "gogo launch report: Treasure Adventure Game (1207659013)\n",
        "# renderer: wined3d\n",
        "# runtime: path:",
        "# macos: ",
        "# exit: 1\n",
    ] {
        assert!(report.contains(want), "{want:?} in:\n{report}");
    }
    // Wine's stdout and stderr reach the log through separate pipes, so the
    // two lines can land in either order.
    let (_, tail) = report
        .split_once("--- last 40 log lines ---\n")
        .unwrap_or_else(|| panic!("no log tail in:\n{report}"));
    for want in ["fake-wine stdout line\n", "fake-wine stderr line\n"] {
        assert!(tail.contains(want), "{want:?} in:\n{report}");
    }
    assert!(!report.contains("# prefix:"), "{report}");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #78, the real `next_renderer`: after what setup last applied, in this
/// game's order, written to L4; then nothing left.
#[test]
fn v2_next_renderer_writes_l4_then_runs_out() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).unwrap();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap();
    let state_path = home.join("games/1207659013/state.toml");
    let state = std::fs::read_to_string(&state_path).unwrap();
    assert!(state.contains("renderer = \"wined3d\""), "{state}");
    // TAG's stub exe doesn't scan: its order is wined3d alone.
    assert_eq!(
        macapp::setup::next_renderer("1207659013", false).unwrap(),
        None
    );
    let l4 = home.join("compat/1207659013.toml");
    assert!(!l4.exists());

    // As if the last setup had applied DXMT: wined3d is next, and a dry run
    // writes nothing.
    std::fs::write(
        &state_path,
        state.replace("renderer = \"wined3d\"", "renderer = \"dxmt/v0.80\""),
    )
    .unwrap();
    assert_eq!(
        macapp::setup::next_renderer("1207659013", true)
            .unwrap()
            .as_deref(),
        Some("wined3d")
    );
    assert!(!l4.exists());
    assert_eq!(
        macapp::setup::next_renderer("1207659013", false)
            .unwrap()
            .as_deref(),
        Some("wined3d")
    );
    assert_eq!(
        std::fs::read_to_string(&l4).unwrap(),
        on_this_os("renderer = \"wined3d\"\n")
    );
    // Setup applies it; the order is used up.
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(out.state.renderer, "wined3d");
    assert_eq!(
        macapp::setup::next_renderer("1207659013", false).unwrap(),
        None
    );
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

// — L1 renderer selection (#70) —

/// A minimal PE32/PE32+ image importing `imports` (one `.rdata` section with
/// the import descriptors and names): enough for the import scanner.
fn pe_with_imports(pe64: bool, imports: &[&str]) -> Vec<u8> {
    const RVA: u32 = 0x1000;
    const OFF: usize = 0x200;
    let imp_len = 20 * (imports.len() + 1);
    let thunk = imp_len;
    let names_off = thunk + 8;
    let mut names = Vec::new();
    let mut name_rvas = Vec::new();
    for n in imports {
        name_rvas.push(RVA + (names_off + names.len()) as u32);
        names.extend_from_slice(n.as_bytes());
        names.push(0);
    }
    let mut sec = Vec::new();
    for name in &name_rvas {
        for v in [RVA + thunk as u32, 0, 0, *name, RVA + thunk as u32] {
            sec.extend_from_slice(&v.to_le_bytes());
        }
    }
    sec.extend_from_slice(&[0; 20 + 8]);
    sec.extend_from_slice(&names);
    let raw = sec.len().next_multiple_of(0x200);
    sec.resize(raw, 0);

    let mut w = Vec::new();
    let u16le = |w: &mut Vec<u8>, v: u16| w.extend_from_slice(&v.to_le_bytes());
    let u32le = |w: &mut Vec<u8>, v: u32| w.extend_from_slice(&v.to_le_bytes());
    w.extend_from_slice(b"PE\0\0");
    let (machine, opt, chars) = if pe64 {
        (0x8664u16, 240u16, 0x0022u16)
    } else {
        (0x014C, 224, 0x0102)
    };
    u16le(&mut w, machine);
    u16le(&mut w, 1);
    w.extend_from_slice(&[0; 12]);
    u16le(&mut w, opt);
    u16le(&mut w, chars);
    u16le(&mut w, if pe64 { 0x20B } else { 0x10B });
    w.extend_from_slice(&[0, 0]);
    for v in [0, raw as u32, 0, 0, RVA] {
        u32le(&mut w, v);
    }
    if pe64 {
        w.extend_from_slice(&0x1_4000_0000u64.to_le_bytes());
    } else {
        u32le(&mut w, 0);
        u32le(&mut w, 0x40_0000);
    }
    u32le(&mut w, 0x1000);
    u32le(&mut w, 0x200);
    for v in [6u16, 0, 0, 0, 6, 0] {
        u16le(&mut w, v);
    }
    for v in [
        0,
        RVA + (raw as u32).next_multiple_of(0x1000),
        OFF as u32,
        0,
    ] {
        u32le(&mut w, v);
    }
    u16le(&mut w, 2);
    u16le(&mut w, 0);
    w.extend(std::iter::repeat_n(0, 4 * if pe64 { 8 } else { 4 }));
    u32le(&mut w, 0);
    u32le(&mut w, 16);
    for i in 0..16 {
        let (va, size) = if i == 1 {
            (RVA, imp_len as u32)
        } else {
            (0, 0)
        };
        u32le(&mut w, va);
        u32le(&mut w, size);
    }
    w.extend_from_slice(b".rdata\0\0");
    for v in [
        sec.len() as u32,
        RVA,
        raw as u32,
        OFF as u32,
        0,
        0,
        0,
        0x4000_0040,
    ] {
        u32le(&mut w, v);
    }
    let mut h = vec![0u8; OFF];
    h[0..2].copy_from_slice(b"MZ");
    h[0x3C..0x40].copy_from_slice(&0x40u32.to_le_bytes());
    h[0x40..0x40 + w.len()].copy_from_slice(&w);
    h.extend_from_slice(&sec);
    h
}

/// A depot tree for `gogid` whose `Game.exe` imports `imports`.
fn depot_game(
    dir: &std::path::Path,
    gogid: &str,
    name: &str,
    pe64: bool,
    imports: &[&str],
) -> std::path::PathBuf {
    let tree = dir.join("depot").join(name);
    std::fs::create_dir_all(&tree).unwrap();
    std::fs::write(
        tree.join(format!("goggame-{gogid}.info")),
        format!(
            r#"{{"name":"{name}","rootGameId":"{gogid}","playTasks":[{{"type":"FileTask","category":"game","path":"Game.exe","isPrimary":true}}]}}"#
        ),
    )
    .unwrap();
    std::fs::write(tree.join("Game.exe"), pe_with_imports(pe64, imports)).unwrap();
    tree
}

fn renderer_events(
    sink: &std::sync::Arc<std::sync::Mutex<Vec<String>>>,
) -> impl FnMut(&ProgressEvent) + use<> {
    let sink = sink.clone();
    move |ev| {
        if let ProgressEvent::RendererSelected {
            renderer, layer, ..
        } = ev
        {
            sink.lock().unwrap().push(format!("{renderer} {layer}"));
        }
    }
}

#[test]
fn d3d11_game_runs_from_a_derived_dxmt_runtime() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };

    // The default engine in the store (a fake that reports a CX version),
    // with the builtins DXMT replaces …
    let base = home.join("runtimes/winecx/24.0.7_7");
    fake_runtime(&base.join("engine"), &tmp.path().join("wine.log"));
    let wine = base.join("engine/bin/wine");
    let script = std::fs::read_to_string(&wine)
        .unwrap()
        .replace("wine-9.0-fake", "wine-9.0 (SikarugirCX 24.0.7)");
    std::fs::write(&wine, script).unwrap();
    let lib = base.join("engine/lib/wine");
    for arch in ["x86_64-windows", "i386-windows", "x86_64-unix"] {
        std::fs::create_dir_all(lib.join(arch)).unwrap();
    }
    std::fs::write(lib.join("i386-windows/d3d11.dll"), "wined3d").unwrap();
    std::fs::create_dir_all(base.join("Frameworks")).unwrap();
    let m = |id: &str, version: &str, entry_rel: &str| macapp::store::ManifestEntry {
        id: id.into(),
        version: version.into(),
        sha256: "0".into(),
        fetched_at: "2026-10-23T00:00:00Z".into(),
        upstream_url: "http://x".into(),
        entry_rel: entry_rel.into(),
        bytes: 1,
        path: None,
    };
    macapp::store::save_manifest(&[m("winecx", "24.0.7_7", "engine/bin/wine")]).unwrap();
    // … and DXMT in the renderer store, as downloaded.
    let dxmt = home.join("renderers/dxmt/v0.80/x86_64/v0.80");
    for (rel, body) in [
        ("i386-windows/d3d11.dll", "dxmt"),
        ("x86_64-windows/d3d11.dll", "dxmt"),
        ("x86_64-unix/winemetal.so", "metal"),
    ] {
        std::fs::create_dir_all(dxmt.join(rel).parent().unwrap()).unwrap();
        std::fs::write(dxmt.join(rel), body).unwrap();
    }
    macapp::store::save_renderer_manifest(&[m("dxmt", "v0.80", "v0.80/x86_64-unix/winemetal.so")])
        .unwrap();

    // Rebel Galaxy's shape: a 32-bit exe importing d3d11. Not its id: the
    // compiled-in compat DB has an entry (with verbs) for that one.
    let tree = depot_game(
        tmp.path(),
        "1000000001",
        "Rebel",
        false,
        &["kernel32.dll", "d3d11.dll", "dxgi.dll"],
    );
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Catalog("winecx".into()),
        runtime_path: None,
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(tmp.path().join("no-such-gogo")),
        library: None,
    };
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let plan = macapp::plan(&opts, None, &mut renderer_events(&events)).expect("plan");
    let sel = plan
        .renderer
        .as_ref()
        .expect("depot lane decides at plan time");
    assert_eq!(sel.renderer.value, "dxmt/v0.80");
    assert_eq!(sel.renderer.layer, macapp::compat::Layer::Auto);
    assert!(
        sel.describe().contains("imports d3d11, dxgi"),
        "{}",
        sel.describe()
    );
    assert_eq!(*events.lock().unwrap(), ["dxmt/v0.80 L1 auto"]);
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    let app = tmp.path().join("out/Rebel.app");
    let toml = std::fs::read_to_string(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
    let t = macapp::launch::LaunchToml::parse(&toml, std::path::Path::new("t")).unwrap();
    assert_eq!(
        t.runtime, "winecx/24.0.7_7",
        "the bundle names the base runtime"
    );
    assert_eq!(t.renderer, "dxmt/v0.80");
    assert!(t.dll_overrides.is_empty(), "no n,b for an engine overlay");
    let notice = std::fs::read_to_string(app.join("Contents/Resources/LICENSE-dxmt.txt")).unwrap();
    assert!(
        notice.contains("LGPL-2.1") && notice.contains("3Shain/dxmt"),
        "{notice}"
    );

    // Setup ran the game on the derived runtime; the base is unchanged.
    let derived = home.join("runtimes/winecx/24.0.7_7+dxmt-v0.80");
    assert_eq!(
        std::fs::read_to_string(derived.join("engine/lib/wine/i386-windows/d3d11.dll")).unwrap(),
        "dxmt"
    );
    assert!(
        derived
            .join("engine/lib/wine/x86_64-unix/winemetal.so")
            .is_file()
    );
    assert_eq!(
        std::fs::read_to_string(lib.join("i386-windows/d3d11.dll")).unwrap(),
        "wined3d"
    );
    assert!(!lib.join("x86_64-unix/winemetal.so").exists());
    let g = home.join("games/1000000001");
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(
        conf.contains("RUNTIME_DIR='runtimes/winecx/24.0.7_7+dxmt-v0.80/engine'"),
        "{conf}"
    );
    assert!(
        conf.contains("FRAMEWORKS='runtimes/winecx/24.0.7_7+dxmt-v0.80/Frameworks'"),
        "{conf}"
    );
    assert!(conf.contains("DLL_OVERRIDES=''"), "{conf}");
    let state = macapp::launch::GameState::load(&g.join("state.toml"))
        .unwrap()
        .unwrap();
    assert_eq!(state.runtime, "winecx/24.0.7_7+dxmt-v0.80");
    assert_eq!(state.renderer, "dxmt/v0.80");
    // The store's reference list keeps both from `prune`.
    let refs: Vec<String> = macapp::store::references()
        .into_iter()
        .map(|r| r.reference)
        .collect();
    assert!(refs.iter().any(|r| r == "winecx/24.0.7_7+dxmt-v0.80"));
    assert!(refs.iter().any(|r| r == "dxmt/v0.80"));

    // An L4 switch to wined3d moves the game back to the base runtime.
    macapp::compat::set_user_keys("1000000001", &[("renderer", Some("wined3d"))]).unwrap();
    let out = macapp::setup::setup("1000000001", None).unwrap();
    assert_eq!(out.state.runtime, "winecx/24.0.7_7");
    assert_eq!(out.state.renderer, "wined3d");
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

#[test]
fn ddraw_game_gets_cnc_ddraw_until_l4_says_otherwise() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let wrapper = tmp.path().join("cnc-ddraw");
    std::fs::create_dir_all(&wrapper).unwrap();
    std::fs::write(wrapper.join("ddraw.dll"), b"MZ-ddraw").unwrap();
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CNC_DDRAW_DIR", &wrapper);
    }
    let runtime_dir = tmp.path().join("runtime");
    fake_runtime(&runtime_dir, &tmp.path().join("wine.log"));
    // Pharaoh's shape: a 32-bit exe importing only ddraw.
    let tree = depot_game(
        tmp.path(),
        "1207659013",
        "Pharaoh",
        false,
        &["kernel32.dll", "ddraw.dll"],
    );
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(tmp.path().join("no-such-gogo")),
        library: None,
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    assert_eq!(
        plan.renderer.as_ref().unwrap().renderer.value,
        "cnc-ddraw/7.1.0.0"
    );
    let mut steps = Vec::new();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |ev| {
        if let ProgressEvent::RecipeStep { verb } = ev {
            steps.push(verb.clone());
        }
    })
    .expect("execute");
    assert!(
        steps.iter().any(|s| s.starts_with("cnc-ddraw")),
        "{steps:?}"
    );

    let app = tmp.path().join("out/Pharaoh.app");
    assert!(
        app.join("Contents/Resources/LICENSE-cnc-ddraw.txt")
            .is_file()
    );
    let g = home.join("games/1207659013");
    assert_eq!(
        std::fs::read(g.join("game/ddraw.dll")).unwrap(),
        b"MZ-ddraw"
    );
    assert!(g.join("game/ddraw.ini").is_file());
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES='ddraw=n,b'"), "{conf}");
    assert!(conf.contains("RENDERER='cnc-ddraw/7.1.0.0'"), "{conf}");

    // `--no-ddraw-wrapper` semantics at the layer level: L4 → wined3d
    // removes gogo's wrapper and its override again.
    macapp::compat::set_user_keys("1207659013", &[("renderer", Some("wined3d"))]).unwrap();
    let out = macapp::setup::setup("1207659013", None).unwrap();
    assert_eq!(out.state.renderer, "wined3d");
    assert!(!g.join("game/ddraw.dll").exists());
    let conf = std::fs::read_to_string(g.join("launch.conf")).unwrap();
    assert!(conf.contains("DLL_OVERRIDES=''"), "{conf}");
    unsafe {
        std::env::remove_var("GOGO_CNC_DDRAW_DIR");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);
}

// — compat entries drive the build and setup (#74) —

/// An L3 entry (through `GOGO_COMPAT_DIR`) with exe/renderer/verbs/env/args:
/// the plan shows its status, the bundle TOML bakes its exe, renderer, args,
/// env and DLL overrides over L1 and `goggame-*.info`, and setup runs its
/// verbs through winetricks on top of the L1 ones (#128).
#[test]
fn compat_entry_drives_build_and_setup() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let db = tmp.path().join("compat-db");
    std::fs::create_dir_all(&db).unwrap();
    std::fs::write(
        db.join("1435582019.toml"),
        r#"
title    = "Rebel Galaxy"
exe      = 'bin\RealGame.exe'
verbs    = ["d3dx9_43", "xact"]
args     = ["-windowed"]
dll_overrides = { xinput1_3 = "n,b" }
"#
        .to_string()
            + &on_this_os(
                r#"renderer = "wined3d"
env      = { WINEMSYNC = "1" }
status   = "boots"
tested   = [{ runtime = "winecx-24.0.7_7", compositor = { name = "macos", version = "27.0.1" }, gpu_driver = { vendor = "apple", version = "27.0.1" }, date = 2026-10-22 }]
"#,
            ),
    )
    .unwrap();
    let wt_log = tmp.path().join("winetricks.log");
    let wt = tmp.path().join("winetricks");
    std::fs::write(
        &wt,
        format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\n",
            wt_log.display()
        ),
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wt, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_COMPAT_DIR", &db);
        std::env::set_var("WINETRICKS", &wt);
    }
    let runtime_dir = tmp.path().join("runtime");
    fake_runtime(&runtime_dir, &tmp.path().join("wine.log"));
    // A D3D11 launcher as the info's game task (L1: dxmt + d3dx11_43), and
    // the real game exe the compat entry points at.
    let tree = depot_game(
        tmp.path(),
        "1435582019",
        "Rebel Galaxy",
        true,
        &["kernel32.dll", "d3d11.dll", "d3dx11_43.dll"],
    );
    std::fs::create_dir_all(tree.join("bin")).unwrap();
    std::fs::write(tree.join("bin/RealGame.exe"), b"MZ").unwrap();
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(tmp.path().join("no-such-gogo")),
        library: None,
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    assert_eq!(
        plan.compat.as_ref().unwrap().status_line(),
        "known to boot on winecx-24.0.7_7 (2026-10-22)"
    );
    let sel = plan.renderer.as_ref().unwrap();
    assert_eq!(
        (sel.renderer.value.as_str(), sel.renderer.layer),
        ("wined3d", macapp::compat::Layer::Db)
    );
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    let app = tmp.path().join("out/Rebel Galaxy.app");
    let toml = std::fs::read_to_string(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
    let baked = macapp::launch::LaunchToml::parse(&toml, std::path::Path::new("t")).unwrap();
    assert_eq!(baked.exe, r"C:\GOG\Rebel Galaxy\bin\RealGame.exe", "{toml}");
    assert_eq!(baked.workdir, r"C:\GOG\Rebel Galaxy\bin");
    assert_eq!(baked.renderer, "wined3d");
    assert_eq!(baked.args, ["-windowed"]);
    assert_eq!(baked.env["WINEMSYNC"], "1");
    assert_eq!(baked.dll_overrides["xinput1_3"], "n,b");
    // The TOML keeps L1 verbs (design 16 §2.2); setup adds L3's.
    assert_eq!(baked.verbs, ["d3dx11_43"]);
    let runs = std::fs::read_to_string(&wt_log).expect("fake winetricks ran");
    assert_eq!(
        runs.lines().collect::<Vec<_>>(),
        ["-q d3dx11_43 d3dx9_43 xact"]
    );
    let conf = std::fs::read_to_string(home.join("games/1435582019/launch.conf")).unwrap();
    assert!(
        conf.contains(r"EXE='C:\GOG\Rebel Galaxy\bin\RealGame.exe'"),
        "{conf}"
    );
    assert!(
        conf.contains("VERBS=('d3dx11_43' 'd3dx9_43' 'xact')"),
        "{conf}"
    );
    assert!(conf.contains("DLL_OVERRIDES='xinput1_3=n,b'"), "{conf}");

    unsafe {
        std::env::remove_var("WINETRICKS");
        std::env::remove_var("GOGO_COMPAT_DIR");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);
}

// — playTasks as launch variants (#85) —

/// A TDR-like game: every runnable `playTasks` entry is baked as a
/// `[[variant]]`, the primary's `-f` becomes the default args, and an L4
/// `variant` makes setup switch exe, workdir and args. An unknown name
/// fails setup with the names listed and leaves the applied config alone.
#[test]
fn l4_variant_switches_exe_and_args() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    let db = tmp.path().join("compat-db");
    std::fs::create_dir_all(&db).unwrap();
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_COMPAT_DIR", &db);
    }
    let runtime_dir = tmp.path().join("runtime");
    fake_runtime(&runtime_dir, &tmp.path().join("wine.log"));
    let gogid = "1146738698";
    let tree = depot_game(
        tmp.path(),
        gogid,
        "Carmageddon TDR 2000",
        false,
        &["kernel32.dll"],
    );
    std::fs::write(
        tree.join(format!("goggame-{gogid}.info")),
        r#"{"gameId":"1146738698","rootGameId":"1146738698","name":"Carmageddon TDR 2000",
          "playTasks":[
            {"category":"game","isPrimary":true,"name":"Carmageddon TDR 2000",
             "path":"Game.exe","arguments":"-f","type":"FileTask"},
            {"category":"game","name":"Carmageddon TDR 2000 (safe mode)",
             "path":"Game.exe","arguments":"-s","type":"FileTask"},
            {"category":"tool","name":"Settings","path":"tools\\Setup.exe","type":"FileTask"},
            {"category":"document","name":"Manual","path":"manual.pdf","type":"FileTask"},
            {"category":"other","name":"Support","link":"https://gog.com","type":"URLTask"}
          ]}"#,
    )
    .unwrap();
    std::fs::create_dir_all(tree.join("tools")).unwrap();
    std::fs::write(tree.join("tools/Setup.exe"), b"MZ").unwrap();
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(tmp.path().join("no-such-gogo")),
        library: None,
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    let app = tmp.path().join("out/Carmageddon TDR 2000.app");
    let toml = std::fs::read_to_string(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
    let baked = macapp::launch::LaunchToml::parse(&toml, std::path::Path::new("t")).unwrap();
    let dir = r"C:\GOG\Carmageddon TDR 2000";
    assert_eq!(baked.exe, format!(r"{dir}\Game.exe"), "{toml}");
    assert_eq!(baked.args, ["-f"]);
    let names: Vec<&str> = baked.variants.iter().map(|v| v.name.as_str()).collect();
    assert_eq!(
        names,
        [
            "Carmageddon TDR 2000",
            "Carmageddon TDR 2000 (safe mode)",
            "Settings"
        ],
        "{toml}"
    );
    assert_eq!(baked.variants[2].exe, format!(r"{dir}\tools\Setup.exe"));
    assert_eq!(baked.variants[2].workdir, format!(r"{dir}\tools"));
    let conf_path = home.join(format!("games/{gogid}/launch.conf"));
    let conf = std::fs::read_to_string(&conf_path).unwrap();
    assert!(conf.contains(&format!("EXE='{dir}\\Game.exe'")), "{conf}");
    assert!(conf.contains("ARGS=('-f')"), "{conf}");

    let l4 = home.join(format!("compat/{gogid}.toml"));
    std::fs::create_dir_all(l4.parent().unwrap()).unwrap();
    std::fs::write(&l4, "variant = \"Carmageddon TDR 2000 (safe mode)\"\n").unwrap();
    macapp::setup::setup(gogid, None).expect("setup with a variant");
    let conf = std::fs::read_to_string(&conf_path).unwrap();
    assert!(conf.contains(&format!("EXE='{dir}\\Game.exe'")), "{conf}");
    assert!(conf.contains("ARGS=('-s')"), "{conf}");

    std::fs::write(&l4, "variant = \"Settings\"\n").unwrap();
    macapp::setup::setup(gogid, None).expect("setup with a variant");
    let conf = std::fs::read_to_string(&conf_path).unwrap();
    assert!(
        conf.contains(&format!("EXE='{dir}\\tools\\Setup.exe'")),
        "{conf}"
    );
    assert!(conf.contains(&format!("WORKDIR='{dir}\\tools'")), "{conf}");
    assert!(conf.contains("ARGS=()"), "{conf}");

    std::fs::write(&l4, "variant = \"Turbo\"\n").unwrap();
    let err = macapp::setup::setup(gogid, None).unwrap_err().to_string();
    assert!(
        err.contains(r#"unknown variant "Turbo"; available: "Carmageddon TDR 2000", "Carmageddon TDR 2000 (safe mode)", "Settings""#),
        "{err}"
    );
    assert_eq!(std::fs::read_to_string(&conf_path).unwrap(), conf);

    unsafe {
        std::env::remove_var("GOGO_COMPAT_DIR");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);
}

/// An L3 `runtime` pins the auto ladder to that store runtime, even when a
/// newer one of the same lane is cached (#74).
#[test]
fn compat_runtime_pins_the_auto_ladder() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    for (ver, label) in [("26.3-20261014", "20261014"), ("26.3-20261006", "20261006")] {
        let bin = home.join(format!("runtimes/winecx26/{ver}/engine/bin"));
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(home.join(format!("runtimes/winecx26/{ver}/Frameworks"))).unwrap();
        std::fs::write(
            bin.join("wine"),
            format!("#!/bin/sh\necho 'wine-11.0 (build {label})'\n"),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(bin.join("wine"), std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    std::fs::write(
        home.join("runtimes/manifest.json"),
        r#"[{"id":"winecx26","version":"26.3-20261014","sha256":"0","fetched_at":"2026-02-01T00:00:00Z","upstream_url":"x","entry_rel":"engine/bin/wine","bytes":16},
{"id":"winecx26","version":"26.3-20261006","sha256":"0","fetched_at":"2026-01-01T00:00:00Z","upstream_url":"x","entry_rel":"engine/bin/wine","bytes":16}]"#,
    )
    .unwrap();
    let db = tmp.path().join("compat-db");
    std::fs::create_dir_all(&db).unwrap();
    std::fs::write(
        db.join("1207659013.toml"),
        on_this_os("runtime = \"winecx26/26.3-20261006\"\n"),
    )
    .unwrap();
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_COMPAT_DIR", &db);
    }
    let tree = depot_game(tmp.path(), "1207659013", "Pinned", false, &["kernel32.dll"]);
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Auto,
        runtime_path: None,
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: None,
        library: None,
    };
    let pinned = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    std::fs::remove_file(db.join("1207659013.toml")).unwrap();
    let unpinned = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    unsafe {
        std::env::remove_var("GOGO_COMPAT_DIR");
        std::env::remove_var("GOGO_HOME");
    }
    drop(guard);
    assert_eq!(pinned.runtime.version, "wine-11.0 (build 20261006)");
    assert_eq!(unpinned.runtime.version, "wine-11.0 (build 20261014)");
    assert_eq!(pinned.compat.unwrap().status_line(), "untested");
}

/// #69: two store runtimes A and B. Build on A, retarget to B: L4 says B,
/// setup runs `wineboot -u` with B's wine, the launcher execs B's wine, and
/// the signed bundle is byte-for-byte what was built (`codesign --verify`
/// where codesign exists). `prune A` refuses while a game still uses A and
/// succeeds once nothing does. A failed setup and a pruned runtime both end
/// up in the run log.
#[test]
fn retarget_moves_a_game_to_another_runtime_without_touching_the_bundle() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let (log_a, log_b) = (tmp.path().join("wine-a.log"), tmp.path().join("wine-b.log"));
    let m = |id: &str, version: &str| macapp::store::ManifestEntry {
        id: id.into(),
        version: version.into(),
        sha256: "0".into(),
        fetched_at: "2026-10-23T00:00:00Z".into(),
        upstream_url: "http://x".into(),
        entry_rel: "bin/wine".into(),
        bytes: 1,
        path: None,
    };
    fake_runtime(&home.join("runtimes/wine-staging/11.18"), &log_a);
    fake_runtime(&home.join("runtimes/wine-devel/11.19"), &log_b);
    macapp::store::save_manifest(&[m("wine-staging", "11.18"), m("wine-devel", "11.19")]).unwrap();

    let gogid = "1207659013";
    let tree = depot_game(tmp.path(), gogid, "Retarget Game", false, &["kernel32.dll"]);
    // A fake gogo for the launcher's setup: fails the way a runtime that
    // isn't in the store does.
    let gogo = tmp.path().join("fake-gogo");
    write_exec(
        &gogo,
        "#!/bin/sh\necho 'warning: noise'\n\
         echo \"error: runtime \\`wine-staging/11.18\\` is not in the store\" >&2\nexit 1\n",
    );
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Catalog("wine-staging".into()),
        runtime_path: None,
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(gogo),
        library: None,
    };
    let codesign = std::path::Path::new("/usr/bin/codesign").is_file();
    let policy = if codesign {
        CodesignPolicy::Adhoc
    } else {
        CodesignPolicy::Skip
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, policy, &mut |_| {}).expect("execute");
    let app = tmp.path().join("out/Retarget Game.app");
    let toml = std::fs::read_to_string(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
    assert!(toml.contains("runtime = \"wine-staging/11.18\""), "{toml}");
    let built = tree_digest(&app);
    let g = home.join("games").join(gogid);
    let state = || {
        macapp::launch::GameState::load(&g.join("state.toml"))
            .unwrap()
            .unwrap()
    };
    assert_eq!(state().runtime, "wine-staging/11.18");

    // A is in use: prune keeps it.
    let out = macapp::store::prune(&["wine-staging".into()]).unwrap();
    assert!(out.removed.is_empty());
    assert_eq!(out.kept[0].1[0].gogid, gogid);

    // Retarget by bundle path: L4 + setup on B (a new engine: wineboot -u).
    std::fs::write(&log_b, "").unwrap();
    let target = macapp::setup::target_gogid(&app.to_string_lossy()).unwrap();
    assert_eq!(target, gogid);
    let out = macapp::setup::retarget(&target, &[("runtime", Some("wine-devel/11.19"))]).unwrap();
    assert_eq!(out.changes.len(), 1);
    let setup = out.setup.expect("the game has state").expect("setup on B");
    assert!(setup.prefix_updated);
    assert_eq!(setup.state.runtime, "wine-devel/11.19");
    let l4 = std::fs::read_to_string(home.join("compat").join(format!("{gogid}.toml"))).unwrap();
    assert!(l4.contains("runtime = \"wine-devel/11.19\""), "{l4}");
    assert!(
        std::fs::read_to_string(&log_b)
            .unwrap()
            .contains("wineboot -u"),
        "setup updated the prefix with B"
    );
    assert!(g.join("prefix/dosdevices/z:").symlink_metadata().is_err());
    // Retargeting again changes nothing and runs no setup.
    let again = macapp::setup::retarget(gogid, &[("runtime", Some("wine-devel/11.19"))]).unwrap();
    assert!(again.changes.is_empty() && again.setup.is_none());

    // The launcher execs B's wine (fresh stamp: no setup).
    let launch = |extra: &[(&str, &std::path::Path)]| {
        let mut cmd = std::process::Command::new(app.join("Contents/MacOS/Retarget Game"));
        cmd.env_clear()
            .env("HOME", &home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("GOGO_LAUNCHER_NO_DIALOG", "1");
        for (k, v) in extra {
            cmd.env(k, v);
        }
        cmd.output().unwrap()
    };
    std::fs::write(&log_a, "").unwrap();
    std::fs::write(&log_b, "").unwrap();
    let run = launch(&[]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    let b = std::fs::read_to_string(&log_b).unwrap();
    assert!(b.contains(r"C:\GOG\Retarget Game\Game.exe"), "{b}");
    assert_eq!(std::fs::read_to_string(&log_a).unwrap(), "", "A never ran");
    let logs = home.join("Library/Logs/gogo").join(gogid);
    let latest = std::fs::read_to_string(logs.join("latest.log")).unwrap();
    assert!(latest.contains("# runtime: wine-devel/11.19\n"), "{latest}");

    // The bundle is what was built, and still verifies.
    assert_eq!(built, tree_digest(&app), "retarget never writes the bundle");
    if codesign {
        let v = std::process::Command::new("/usr/bin/codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app)
            .output()
            .unwrap();
        assert!(v.status.success(), "{}", String::from_utf8_lossy(&v.stderr));
    }

    // Nothing references A any more: prune removes it. B stays.
    let out = macapp::store::prune(&["wine-staging".into(), "wine-devel".into()]).unwrap();
    assert_eq!(out.removed, [home.join("runtimes/wine-staging")]);
    assert_eq!(out.kept.len(), 1);
    assert_eq!(out.kept[0].0, "wine-devel");

    // L4 back to A, which is gone: setup fails, the run says so in its
    // header and runs on what was last applied (B).
    macapp::compat::set_user_keys(gogid, &[("runtime", Some("wine-staging/11.18"))]).unwrap();
    std::fs::write(&log_b, "").unwrap();
    let run = launch(&[]);
    assert!(
        run.status.success(),
        "{}",
        String::from_utf8_lossy(&run.stderr)
    );
    assert!(
        std::fs::read_to_string(&log_b)
            .unwrap()
            .contains("Game.exe")
    );
    let latest = std::fs::read_to_string(logs.join("latest.log")).unwrap();
    assert!(
        latest.contains(
            "# setup: setup failed (exit 1): error: runtime `wine-staging/11.18` is not in \
             the store; running the last applied config\n"
        ),
        "{latest}"
    );

    // B pruned behind the game's back: the launcher refuses, and says why
    // in the run log.
    std::fs::remove_dir_all(home.join("runtimes/wine-devel")).unwrap();
    let run = launch(&[]);
    assert_eq!(run.status.code(), Some(1));
    let latest = std::fs::read_to_string(logs.join("latest.log")).unwrap();
    assert!(
        latest.contains("runtime wine-devel/11.19 is not in the runtime store"),
        "{latest}"
    );
    assert!(
        latest.contains("# exit: 127 (runtime missing)\n"),
        "{latest}"
    );

    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #110, design 16 decision 5 (`flags > L4`): a build-time `--renderer` /
/// `--runtime` replaces an existing L4 value for its key (the rest of the
/// file is kept, comments included) and is reported; a key L4 doesn't set,
/// or no L4 file at all, gets nothing written. A `--renderer d3dmetal` the
/// #71 gate sets aside (32-bit, no consent) leaves L4 alone, and a pick in
/// the bare `--runtime` menu (#76) counts as the flag.
#[test]
fn build_flags_replace_existing_l4_values() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let m = |id: &str, version: &str| macapp::store::ManifestEntry {
        id: id.into(),
        version: version.into(),
        sha256: "0".into(),
        fetched_at: "2026-10-23T00:00:00Z".into(),
        upstream_url: "http://x".into(),
        entry_rel: "bin/wine".into(),
        bytes: 1,
        path: None,
    };
    fake_runtime(
        &home.join("runtimes/wine-staging/11.18"),
        &tmp.path().join("a.log"),
    );
    fake_runtime(
        &home.join("runtimes/wine-devel/11.19"),
        &tmp.path().join("b.log"),
    );
    // The default track cached too, so the `auto` ladder never downloads.
    fake_runtime(
        &home.join("runtimes/winecx26/26.3-20261014"),
        &tmp.path().join("cx.log"),
    );
    macapp::store::save_manifest(&[
        m("wine-staging", "11.18"),
        m("wine-devel", "11.19"),
        m("winecx26", "26.3-20261014"),
    ])
    .unwrap();

    let gogid = "1207659014";
    let tree = depot_game(tmp.path(), gogid, "Flag Game", false, &["kernel32.dll"]);
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Catalog("wine-devel".into()),
        runtime_path: None,
        out_dir: tmp.path().join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Force(macapp::Renderer::Wined3d),
        portable: false,
        gogo_path: Some(tmp.path().join("fake-gogo")),
        library: None,
    };
    let l4_path = home.join("compat").join(format!("{gogid}.toml"));
    let build = |opts: &MacAppOptions, prompt: Option<&gogo::macapp::PromptFn>| {
        let sets = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let sink = sets.clone();
        let mut emit = move |ev: &ProgressEvent| {
            assert!(
                !matches!(ev, ProgressEvent::RuntimeDownloadStarted { .. }),
                "hermetic: {ev:?}"
            );
            if let ProgressEvent::UserOverrideSet { key, old, new, .. } = ev {
                sink.lock()
                    .unwrap()
                    .push((key.clone(), old.clone(), new.clone()));
            }
        };
        let plan = macapp::plan(opts, prompt, &mut emit).expect("plan");
        macapp::execute(&plan, CodesignPolicy::Skip, &mut emit).expect("execute");
        let state =
            macapp::launch::GameState::load(&home.join("games").join(gogid).join("state.toml"))
                .unwrap()
                .unwrap();
        let sets = sets.lock().unwrap().clone();
        (state, sets)
    };
    let s = |v: &str| Some(v.to_string());

    // No L4: the flags are baked, no file appears.
    let (state, sets) = build(&opts, None);
    assert!(sets.is_empty(), "{sets:?}");
    assert!(!l4_path.exists(), "a build never creates an override file");
    assert_eq!(
        (state.runtime.as_str(), state.renderer.as_str()),
        ("wine-devel/11.19", "wined3d")
    );

    // L4 sets both keys (a retarget, "Try next renderer"): the flags replace
    // them, the user's other keys and comments stay, and setup applies them.
    std::fs::create_dir_all(l4_path.parent().unwrap()).unwrap();
    std::fs::write(
        &l4_path,
        on_this_os(
            "# my notes\nruntime = \"wine-staging/11.18\"\nrenderer = \"dxmt/v0.80\"\n\
             env = { FOO = \"1\" }\n",
        ),
    )
    .unwrap();
    let (state, sets) = build(&opts, None);
    assert_eq!(
        sets,
        vec![
            ("renderer".into(), s("dxmt/v0.80"), s("wined3d")),
            (
                "runtime".into(),
                s("wine-staging/11.18"),
                s("wine-devel/11.19")
            ),
        ]
    );
    let l4 = std::fs::read_to_string(&l4_path).unwrap();
    assert!(l4.contains("# my notes"), "{l4}");
    assert!(l4.contains("runtime = \"wine-devel/11.19\""), "{l4}");
    assert!(l4.contains("renderer = \"wined3d\""), "{l4}");
    assert!(l4.contains("env = { FOO = \"1\" }"), "{l4}");
    assert_eq!(
        (state.runtime.as_str(), state.renderer.as_str()),
        ("wine-devel/11.19", "wined3d")
    );

    // A key L4 doesn't set gets nothing, even with its flag given.
    std::fs::write(&l4_path, on_this_os("runtime = \"wine-staging/11.18\"\n")).unwrap();
    let (_, sets) = build(&opts, None);
    assert_eq!(
        sets,
        vec![(
            "runtime".into(),
            s("wine-staging/11.18"),
            s("wine-devel/11.19")
        )]
    );
    assert!(
        !std::fs::read_to_string(&l4_path)
            .unwrap()
            .contains("renderer")
    );

    // `--renderer d3dmetal` on a 32-bit game is set aside (#71): L4 keeps
    // its renderer.
    std::fs::write(&l4_path, on_this_os("renderer = \"wined3d\"\n")).unwrap();
    let d3dmetal = MacAppOptions {
        renderer: macapp::RendererChoice::Force(macapp::Renderer::D3dMetal),
        ..opts.clone()
    };
    let (state, sets) = build(&d3dmetal, None);
    assert!(sets.is_empty(), "{sets:?}");
    assert_eq!(
        std::fs::read_to_string(&l4_path).unwrap(),
        on_this_os("renderer = \"wined3d\"\n")
    );
    assert_eq!(state.renderer, "wined3d");

    // Bare `--runtime` (#76): the menu pick is the flag.
    std::fs::write(&l4_path, on_this_os("runtime = \"wine-staging/11.18\"\n")).unwrap();
    let pick: std::sync::Arc<gogo::macapp::PromptFn> =
        std::sync::Arc::new(|spec: &gogo::macapp::PromptSpec| match spec.kind {
            gogo::macapp::PromptKind::Select => spec
                .items
                .iter()
                .position(|i| i.starts_with("wine-devel 11.19"))
                .map(gogo::macapp::PromptAnswer::Index),
            _ => None,
        });
    let menu = MacAppOptions {
        mode: RuntimeMode::Auto,
        runtime_menu: true,
        renderer: macapp::RendererChoice::Auto,
        ..opts.clone()
    };
    let (state, sets) = build(&menu, Some(pick.as_ref()));
    assert_eq!(
        sets,
        vec![(
            "runtime".into(),
            s("wine-staging/11.18"),
            s("wine-devel/11.19")
        )]
    );
    assert_eq!(state.runtime, "wine-devel/11.19");
    // Without a flag or a menu, L4 stays and wins at setup.
    let ladder = MacAppOptions {
        runtime_menu: false,
        ..menu
    };
    std::fs::write(&l4_path, on_this_os("runtime = \"wine-staging/11.18\"\n")).unwrap();
    let (state, sets) = build(&ladder, None);
    assert!(sets.is_empty(), "{sets:?}");
    assert_eq!(state.runtime, "wine-staging/11.18");

    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

// — `gogo mac-app doctor` (#79) —

/// A built and set-up v2 game for the doctor tests: winecx in the store,
/// DXMT in the renderer store and its derived runtime, a 32-bit d3d11 game
/// (gogid 1000000001). GOGO_HOME must already point at `home`. Returns the
/// `.app`.
fn doctor_game(tmp: &std::path::Path, home: &std::path::Path) -> std::path::PathBuf {
    let base = home.join("runtimes/winecx/24.0.7_7");
    fake_runtime(&base.join("engine"), &tmp.join("wine.log"));
    let wine = base.join("engine/bin/wine");
    let script = std::fs::read_to_string(&wine)
        .unwrap()
        .replace("wine-9.0-fake", "wine-9.0 (SikarugirCX 24.0.7)");
    std::fs::write(&wine, script).unwrap();
    for arch in ["x86_64-windows", "i386-windows", "x86_64-unix"] {
        std::fs::create_dir_all(base.join("engine/lib/wine").join(arch)).unwrap();
    }
    std::fs::create_dir_all(base.join("Frameworks")).unwrap();
    let m = |id: &str, version: &str, entry_rel: &str| macapp::store::ManifestEntry {
        id: id.into(),
        version: version.into(),
        sha256: "0".into(),
        fetched_at: "2026-10-23T00:00:00Z".into(),
        upstream_url: "http://x".into(),
        entry_rel: entry_rel.into(),
        bytes: 1,
        path: None,
    };
    macapp::store::save_manifest(&[m("winecx", "24.0.7_7", "engine/bin/wine")]).unwrap();
    let dxmt = home.join("renderers/dxmt/v0.80/x86_64/v0.80");
    for rel in ["i386-windows/d3d11.dll", "x86_64-unix/winemetal.so"] {
        std::fs::create_dir_all(dxmt.join(rel).parent().unwrap()).unwrap();
        std::fs::write(dxmt.join(rel), "dxmt").unwrap();
    }
    macapp::store::save_renderer_manifest(&[m("dxmt", "v0.80", "v0.80/x86_64-unix/winemetal.so")])
        .unwrap();
    let tree = depot_game(
        tmp,
        "1000000001",
        "Rebel",
        false,
        &["kernel32.dll", "d3d11.dll"],
    );
    let opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Catalog("winecx".into()),
        runtime_path: None,
        out_dir: tmp.join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(tmp.join("no-such-gogo")),
        library: None,
    };
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");
    tmp.join("out/Rebel.app")
}

/// #82: a store and state dir from before the arch-keyed catalog — DXMT
/// at `renderers/dxmt/<ver>/` with no `<arch>` level, cnc-ddraw where it
/// lived before the renderer store (`runtimes/cnc-ddraw/<ver>/`, in the
/// runtime manifest) — still pass doctor, re-derive at setup and retarget,
/// read in place as x86_64 with nothing downloaded.
#[test]
fn doctor_setup_and_retarget_work_on_a_store_from_before_arch_keys() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let home = t.join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CONFIG", t.join("config.toml"));
        std::env::remove_var("GOGO_COMPAT_DIR");
        std::env::remove_var("GOGO_CNC_DDRAW_DIR");
    }
    doctor_game(t, &home);
    let host = doctor_host(t, true);
    let gogid = "1000000001";

    // The old layouts.
    let dxmt = home.join("renderers/dxmt/v0.80");
    std::fs::rename(dxmt.join("x86_64/v0.80"), t.join("dxmt-aside")).unwrap();
    std::fs::remove_dir(dxmt.join("x86_64")).unwrap();
    std::fs::rename(t.join("dxmt-aside"), dxmt.join("v0.80")).unwrap();
    let ddraw = home.join("runtimes/cnc-ddraw/v7.1.0.0");
    std::fs::create_dir_all(&ddraw).unwrap();
    std::fs::write(ddraw.join("ddraw.dll"), "cnc-ddraw").unwrap();
    let mut manifest = macapp::store::load_manifest();
    manifest.push(macapp::store::ManifestEntry {
        id: "cnc-ddraw".into(),
        version: "v7.1.0.0".into(),
        sha256: "0".into(),
        fetched_at: "2026-10-19T00:00:00Z".into(),
        upstream_url: "http://x".into(),
        entry_rel: "ddraw.dll".into(),
        bytes: 1,
        path: None,
    });
    macapp::store::save_manifest(&manifest).unwrap();

    assert!(not_ok(gogid, &host).is_empty());

    // Setup's stamp: a derived runtime gone is rebuilt from the flat DXMT.
    let derived = home.join("runtimes/winecx/24.0.7_7+dxmt-v0.80");
    std::fs::remove_dir_all(&derived).unwrap();
    let out = macapp::setup::setup(gogid, None).unwrap();
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    assert_eq!(out.state.renderer, "dxmt/v0.80");
    assert!(
        derived
            .join("engine/lib/wine/x86_64-unix/winemetal.so")
            .is_file()
    );
    assert!(not_ok(gogid, &host).is_empty());

    // --retarget to cnc-ddraw: the pre-#70 copy, not a download.
    let r = macapp::setup::retarget(gogid, &[("renderer", Some("cnc-ddraw"))]).unwrap();
    let out = r.setup.expect("setup ran").unwrap();
    assert!(out.warnings.is_empty(), "{:?}", out.warnings);
    assert!(
        out.state.renderer.starts_with("cnc-ddraw"),
        "{}",
        out.state.renderer
    );
    assert!(!home.join("renderers/cnc-ddraw").exists());
    assert!(not_ok(gogid, &host).is_empty());

    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// A host whose codesign is a stub (`ok` or not), with Rosetta "installed".
fn doctor_host(tmp: &std::path::Path, codesign_ok: bool) -> macapp::doctor::Host {
    let codesign = tmp.join(if codesign_ok {
        "codesign-ok"
    } else {
        "codesign-bad"
    });
    write_exec(
        &codesign,
        if codesign_ok {
            "#!/bin/sh\nexit 0\n"
        } else {
            "#!/bin/sh\necho \"$4: a sealed resource is missing or invalid\" >&2\nexit 1\n"
        },
    );
    let rosetta = tmp.join("rosetta");
    std::fs::write(&rosetta, "").unwrap();
    macapp::doctor::Host {
        codesign: Some(codesign),
        rosetta: Some(rosetta),
        logs: tmp.join("logs"),
    }
}

/// `(check, level)` of every finding that isn't ok.
fn not_ok(target: &str, host: &macapp::doctor::Host) -> Vec<(&'static str, macapp::doctor::Level)> {
    let r = macapp::doctor::doctor(
        target,
        &macapp::doctor::DoctorOptions {
            host: host.clone(),
            stop_leftovers: false,
        },
    )
    .unwrap();
    r.findings
        .iter()
        .filter(|f| f.level != macapp::doctor::Level::Ok)
        .map(|f| (f.check, f.level))
        .collect()
}

#[test]
fn doctor_all_green_then_each_check_fails_in_turn() {
    use macapp::doctor::{DoctorOptions, Level};
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let home = t.join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CONFIG", t.join("config.toml"));
        std::env::remove_var("GOGO_COMPAT_DIR");
    }
    let app = doctor_game(t, &home).canonicalize().unwrap();
    let host = doctor_host(t, true);
    let gogid = "1000000001";
    let g = home.join("games").join(gogid);

    // All green, by gogid and by bundle path.
    let r = macapp::doctor::doctor(
        gogid,
        &DoctorOptions {
            host: host.clone(),
            stop_leftovers: false,
        },
    )
    .unwrap();
    let checks: Vec<&str> = r.findings.iter().map(|f| f.check).collect();
    assert_eq!(
        checks,
        [
            "bundle",
            "codesign",
            "compat",
            "runtime",
            "renderer",
            "stamp",
            "links",
            "rosetta",
            "processes",
            "log"
        ]
    );
    assert!(r.ok(), "{:#?}", r.findings);
    assert!(
        r.findings.iter().all(|f| f.level == Level::Ok),
        "{:#?}",
        r.findings
    );
    let renderer = &r.findings[4].message;
    assert!(
        renderer.contains("winecx/24.0.7_7+dxmt-v0.80 has x86_64-unix/winemetal.so"),
        "{renderer}"
    );
    assert_eq!(r.bundle.as_deref(), Some(app.as_path()));
    assert!(not_ok(&app.to_string_lossy(), &host).is_empty());

    // Each check fails (or warns) alone.
    assert_eq!(
        not_ok(gogid, &doctor_host(t, false)),
        [("codesign", Level::Fail)]
    );
    let r = macapp::doctor::doctor(
        gogid,
        &DoctorOptions {
            host: doctor_host(t, false),
            stop_leftovers: false,
        },
    )
    .unwrap();
    assert!(!r.ok());
    assert!(
        r.findings[1]
            .message
            .contains("a sealed resource is missing or invalid"),
        "{:?}",
        r.findings[1]
    );

    let mut no_rosetta = host.clone();
    no_rosetta.rosetta = Some(t.join("no-rosetta"));
    assert_eq!(not_ok(gogid, &no_rosetta), [("rosetta", Level::Fail)]);
    let r = macapp::doctor::doctor(
        gogid,
        &DoctorOptions {
            host: no_rosetta,
            stop_leftovers: false,
        },
    )
    .unwrap();
    let rosetta = r.findings.iter().find(|f| f.check == "rosetta").unwrap();
    assert!(
        rosetta
            .message
            .contains("winecx/24.0.7_7: Rosetta-only runtime on a Mac without Rosetta"),
        "{}",
        rosetta.message
    );

    let base = home.join("runtimes/winecx/24.0.7_7");
    std::fs::rename(&base, t.join("aside")).unwrap();
    assert_eq!(not_ok(gogid, &host), [("runtime", Level::Fail)]);
    std::fs::rename(t.join("aside"), &base).unwrap();

    let metal =
        home.join("runtimes/winecx/24.0.7_7+dxmt-v0.80/engine/lib/wine/x86_64-unix/winemetal.so");
    std::fs::remove_file(&metal).unwrap();
    assert_eq!(not_ok(gogid, &host), [("renderer", Level::Fail)]);
    std::fs::write(&metal, "dxmt").unwrap();

    std::fs::rename(g.join("prefix"), t.join("prefix-aside")).unwrap();
    assert_eq!(not_ok(gogid, &host), [("stamp", Level::Fail)]);
    std::fs::rename(t.join("prefix-aside"), g.join("prefix")).unwrap();

    let docs = g.join("prefix/drive_c/users/someone/Documents");
    std::fs::create_dir_all(docs.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink("/Users/someone/Documents", &docs).unwrap();
    assert_eq!(not_ok(gogid, &host), [("links", Level::Fail)]);
    std::fs::remove_file(&docs).unwrap();

    std::fs::rename(&app, t.join("app-aside")).unwrap();
    assert_eq!(not_ok(gogid, &host), [("bundle", Level::Fail)]);
    std::fs::rename(t.join("app-aside"), &app).unwrap();

    // Warnings: a known-broken compat entry, a failed last launch, a stale
    // stamp after an L4 edit.
    let db = t.join("compat-db");
    std::fs::create_dir_all(&db).unwrap();
    std::fs::write(
        db.join(format!("{gogid}.toml")),
        on_this_os("status = \"broken\"\nnotes = \"black screen\"\n"),
    )
    .unwrap();
    unsafe { std::env::set_var("GOGO_COMPAT_DIR", &db) };
    assert_eq!(not_ok(gogid, &host), [("compat", Level::Warn)]);
    unsafe { std::env::remove_var("GOGO_COMPAT_DIR") };

    let logs = t.join("logs").join(gogid);
    std::fs::create_dir_all(&logs).unwrap();
    std::fs::write(
        logs.join("20261023-120000-42.log"),
        "# gogo run log: Rebel (1000000001)\n# started: 2026-10-23 12:00:00 +0200\n# ---\n\
         err:module:import_dll Library d3dcompiler_47.dll not found\n# ---\n# exit: 53\n\
         # duration: 1s\n",
    )
    .unwrap();
    std::os::unix::fs::symlink("20261023-120000-42.log", logs.join("latest.log")).unwrap();
    let r = macapp::doctor::doctor(
        gogid,
        &DoctorOptions {
            host: host.clone(),
            stop_leftovers: false,
        },
    )
    .unwrap();
    let log = r.findings.iter().find(|f| f.check == "log").unwrap();
    assert_eq!(log.level, Level::Warn);
    assert!(
        log.message.contains("exited 53 after 1s"),
        "{}",
        log.message
    );
    assert_eq!(
        log.detail,
        ["err:module:import_dll Library d3dcompiler_47.dll not found"]
    );
    assert!(r.ok(), "warnings don't fail");
    std::fs::remove_dir_all(&logs).unwrap();

    // The same renderer the bundle baked, but the L4 bytes changed.
    macapp::compat::set_user_keys(gogid, &[("renderer", Some("dxmt/v0.80"))]).unwrap();
    assert_eq!(not_ok(gogid, &host), [("stamp", Level::Warn)]);

    // D3DMetal as the renderer without consent: a warning (setup falls back
    // to wined3d), next to the stale stamp the L4 edit causes.
    macapp::compat::set_user_keys(gogid, &[("renderer", Some("d3dmetal"))]).unwrap();
    assert_eq!(
        not_ok(gogid, &host),
        [("d3dmetal", Level::Warn), ("stamp", Level::Warn)]
    );
    std::fs::write(t.join("config.toml"), "[mac_app]\nd3dmetal = \"no\"\n").unwrap();
    let r = macapp::doctor::doctor(
        gogid,
        &DoctorOptions {
            host: host.clone(),
            stop_leftovers: false,
        },
    )
    .unwrap();
    let d = r.findings.iter().find(|f| f.check == "d3dmetal").unwrap();
    assert!(d.message.contains("declined"), "{}", d.message);
    assert!(
        d.hint.as_deref().unwrap().contains("d3dmetal = \"yes\""),
        "{d:?}"
    );

    // A host Wine (`path:`) works but warns (#125).
    macapp::compat::set_user_keys(
        gogid,
        &[
            ("renderer", Some("wined3d")),
            (
                "runtime",
                Some(&format!("path:{}", base.join("engine").display())),
            ),
        ],
    )
    .unwrap();
    assert_eq!(
        not_ok(gogid, &host),
        [("runtime", Level::Warn), ("stamp", Level::Warn)]
    );

    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("GOGO_CONFIG");
    }
    drop(guard);
}

/// Not a test: the body of the stub Wine process the leftover-process test
/// runs from a copy of this binary named `wine-stub` (a copied system
/// binary is killed on macOS; a script shows up as its interpreter).
#[test]
#[ignore]
fn stub_wine_process() {
    if std::env::var_os("GOGO_STUB_WINE").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(120));
    }
}

/// A Wine process left in the prefix with no launcher (#103) is reported,
/// spared while a launcher of the game runs, and stopped by
/// `--stop-leftovers`.
#[test]
fn doctor_reports_and_stops_leftover_wine_processes() {
    use macapp::doctor::{DoctorOptions, Level};
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let home = t.join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CONFIG", t.join("config.toml"));
    }
    doctor_game(t, &home);
    let host = doctor_host(t, true);
    let gogid = "1000000001";
    let g = home.join("games").join(gogid);

    let stub = t.join("wine-stub");
    std::fs::copy(std::env::current_exe().unwrap(), &stub).unwrap();
    let mut child = std::process::Command::new(&stub)
        .args([
            "--exact",
            "stub_wine_process",
            "--ignored",
            "--test-threads=1",
        ])
        .env("GOGO_STUB_WINE", "1")
        .current_dir(g.join("prefix/drive_c"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let pid = child.id();
    assert!(
        wait_until(10, || macapp::doctor::prefix_procs(&g.join("prefix"))
            .iter()
            .any(|p| p.pid == pid)),
        "stub {pid} not seen in the prefix"
    );
    let r = |stop| {
        macapp::doctor::doctor(
            gogid,
            &DoctorOptions {
                host: host.clone(),
                stop_leftovers: stop,
            },
        )
        .unwrap()
        .findings
        .into_iter()
        .find(|f| f.check == "processes")
        .unwrap()
    };
    let f = r(false);
    assert_eq!(f.level, Level::Warn, "{f:?}");
    assert!(
        f.message.contains(&format!("{pid} wine-stub")),
        "{}",
        f.message
    );
    assert_eq!(
        f.hint.as_deref(),
        Some("gogo mac-app doctor 1000000001 --stop-leftovers")
    );

    // A live launcher of the game (its `.launchers/<pid>` record): the
    // processes are the running game's, and nothing is stopped.
    let start = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &std::process::id().to_string()])
        .output()
        .unwrap();
    std::fs::create_dir_all(g.join(".launchers")).unwrap();
    let record = g.join(".launchers").join(std::process::id().to_string());
    std::fs::write(&record, String::from_utf8_lossy(&start.stdout).trim()).unwrap();
    let f = r(true);
    assert_eq!(f.level, Level::Ok);
    assert!(f.message.contains("the game is running"), "{}", f.message);
    assert!(child.try_wait().unwrap().is_none(), "stub spared");
    std::fs::remove_file(&record).unwrap();

    let f = r(true);
    assert_eq!(f.level, Level::Ok, "{f:?}");
    assert!(f.message.starts_with("stopped 1 leftover"), "{}", f.message);
    assert!(
        wait_until(5, || child.try_wait().unwrap().is_some()),
        "stub still running"
    );
    let log = std::fs::read_to_string(t.join("wine.log")).unwrap();
    assert!(log.contains("wineserver -k"), "the launcher's teardown ran");
    assert_eq!(r(false).message, "no Wine processes left in the prefix");

    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("GOGO_CONFIG");
    }
    drop(guard);
}

// — portable bundles (#84) —

/// `--portable`: the engine, its dylibs, the game (with cnc-ddraw in it),
/// the files the game's verb installed and the effective config (flags over
/// L4, the GOG.com key and L4's registry value baked) are inside the bundle,
/// and nothing of the builder's state dir or paths is. Its launcher, on a
/// Mac with no gogo, creates the prefix in that user's state dir (wineboot,
/// localized, the game as a writable clone, the verb files, `reg add`s),
/// runs the game, and leaves the bundle byte-for-byte as built; a second
/// launch only runs the game. `doctor` checks it as a portable bundle, and
/// `--retarget`, `next-renderer` and `setup` refuse it, as does a portable
/// `--renderer d3dmetal` at plan time.
#[test]
fn portable_bundle_carries_everything_and_sets_up_outside() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let builder = tmp.path().join("builder");
    let log = tmp.path().join("wine.log");
    let runtime_dir = tmp.path().join("runtime");
    fake_runtime(&runtime_dir, &log);
    // A 32-bit DirectDraw game that imports d3dx9_43 (L1 verb).
    let gogid = "1000000084";
    let tree = depot_game(
        tmp.path(),
        gogid,
        "Pharaoh Gold",
        false,
        &["ddraw.dll", "d3dx9_43.dll"],
    );
    let ddraw = tmp.path().join("ddraw-tree");
    std::fs::create_dir_all(&ddraw).unwrap();
    std::fs::write(ddraw.join("ddraw.dll"), b"MZ-ddraw").unwrap();
    // winetricks: drops the verb's DLL and its override, like the real one.
    let wt = tmp.path().join("fake-winetricks");
    write_exec(
        &wt,
        &format!(
            "#!/bin/sh\necho \"winetricks $*\" >> \"{}\"\n\
             mkdir -p \"$WINEPREFIX/drive_c/windows/syswow64\"\n\
             printf 'MZ-d3dx9' > \"$WINEPREFIX/drive_c/windows/syswow64/d3dx9_43.dll\"\n\
             printf '\\n[Software\\\\\\\\Wine\\\\\\\\DllOverrides] 1\\n\"*d3dx9_43\"=\"native\"\\n' \
             >> \"$WINEPREFIX/user.reg\"\n",
            log.display()
        ),
    );
    // The builder's L4: an env and a registry value (baked), a renderer
    // (beaten by the build's --renderer flag).
    std::fs::create_dir_all(builder.join("compat")).unwrap();
    std::fs::write(
        builder.join(format!("compat/{gogid}.toml")),
        on_this_os("renderer = \"wined3d\"\nenv = { PHARAOH = \"1\" }\n")
            + "[[registry]]\nkey = 'HKCU\\Software\\Impressions'\nname = \"Mode\"\ndata = \"window\"\n",
    )
    .unwrap();
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &builder);
        std::env::set_var("WINETRICKS", &wt);
        std::env::set_var("GOGO_CNC_DDRAW_DIR", &ddraw);
    }
    let out = tmp.path().join("out");
    let mut opts = MacAppOptions {
        installer: None,
        game_tree: Some(tree.clone()),
        name: None,
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir.clone()),
        out_dir: out.clone(),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Force(macapp::Renderer::D3dMetal),
        portable: true,
        gogo_path: None,
        library: None,
    };
    let e = macapp::plan(&opts, None, &mut |_| {}).unwrap_err();
    assert!(
        e.to_string()
            .contains("D3DMetal can't go into a portable bundle"),
        "{e}"
    );
    opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::CncDdraw);
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    assert!(plan.portable);
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    // The layout: everything inside, no prefix, nothing left beside it.
    let app = out.join("Pharaoh Gold.app");
    let res = app.join("Contents/Resources");
    for f in [
        "wine/bin/wine",
        "wine/bin/wineserver",
        "game/Pharaoh Gold/Game.exe",
        "game/Pharaoh Gold/goggame-1000000084.info",
        "game/Pharaoh Gold/ddraw.dll",
        "verbs/syswow64/d3dx9_43.dll",
        "gogo-launch.toml",
        "launch.conf",
        "LICENSE-wine.txt",
        "LICENSE-cnc-ddraw.txt",
        "LICENSE-verbs.txt",
        "LICENSE-winetricks.txt",
    ] {
        assert!(res.join(f).is_file(), "{f} in the bundle");
    }
    let names: Vec<String> = tree_digest(&app).into_iter().map(|(n, _)| n).collect();
    assert!(
        !names
            .iter()
            .any(|n| n.contains("prefix") || n.contains("drive_c")),
        "{names:?}"
    );
    assert_eq!(
        std::fs::read_dir(&out).unwrap().count(),
        1,
        "the staging dir is gone"
    );
    assert!(!builder.join("games").exists(), "builder's state untouched");
    let raw = std::fs::read_to_string(res.join("gogo-launch.toml")).unwrap();
    assert!(!raw.contains(&*tmp.path().to_string_lossy()), "{raw}");
    let t = macapp::launch::LaunchToml::parse(&raw, std::path::Path::new("t")).unwrap();
    assert_eq!(t.gogid, gogid);
    assert!(t.renderer.starts_with("cnc-ddraw"), "flag beats L4: {raw}");
    assert_eq!(t.runtime, "wine-9.0-fake");
    assert_eq!(t.verbs, ["d3dx9_43"]);
    assert_eq!(t.env["PHARAOH"], "1");
    assert_eq!(t.dll_overrides["ddraw"], "n,b");
    assert_eq!(t.dll_overrides["d3dx9_43"], "native");
    let p = t.portable.as_ref().expect("[portable]");
    assert_eq!(p.wine, "wine/bin/wine");
    assert_eq!(p.game, "game/Pharaoh Gold");
    assert_eq!(p.windows.as_deref(), Some("verbs"));
    let gog = p
        .registry
        .iter()
        .find(|r| r.name.as_deref() == Some("PATH"))
        .unwrap();
    assert_eq!(gog.key, r"HKLM\Software\GOG.com\Games\1000000084");
    assert_eq!(gog.data, r"C:\GOG\Pharaoh Gold");
    assert!(gog.wow32);
    assert!(
        p.registry
            .iter()
            .any(|r| r.key == r"HKCU\Software\Impressions" && r.data == "window"),
        "{raw}"
    );
    let built = std::fs::read_to_string(&log).unwrap();
    assert!(built.contains("winetricks -q d3dx9_43"), "{built}");

    // First launch on a Mac with no gogo (another user's home).
    let player = tmp.path().join("player");
    let state = player.join("Library/Application Support/gogo");
    let game = state.join(format!("games/{gogid}"));
    let before = tree_digest(&app);
    let launch = || {
        std::fs::write(&log, "").unwrap();
        let out = std::process::Command::new(app.join("Contents/MacOS/Pharaoh Gold"))
            .env_clear()
            .env("HOME", &player)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("GOGO_LAUNCHER_NO_DIALOG", "1")
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "launcher: {}\n{}",
            String::from_utf8_lossy(&out.stderr),
            std::fs::read_to_string(player.join(format!("Library/Logs/gogo/{gogid}/launch.log")))
                .unwrap_or_default()
        );
        std::fs::read_to_string(&log).unwrap()
    };
    let logged = launch();
    let prefix = game.join("prefix");
    assert!(logged.contains("wineboot -u"), "{logged}");
    assert!(
        logged.contains(&format!("ENV:{}", prefix.display())),
        "{logged}"
    );
    assert!(
        logged.contains(r"reg add HKLM\Software\GOG.com\Games\1000000084 /v PATH /t REG_SZ /d C:\GOG\Pharaoh Gold /f /reg:32"),
        "{logged}"
    );
    assert!(
        logged.contains(r"reg add HKCU\Software\Impressions /v Mode /t REG_SZ /d window /f"),
        "{logged}"
    );
    assert!(logged.contains(r"C:\GOG\Pharaoh Gold\Game.exe"), "{logged}");
    let dllov = logged.lines().find(|l| l.starts_with("DLLOV:")).unwrap();
    assert!(
        dllov.contains("ddraw=n,b") && dllov.contains("d3dx9_43=native"),
        "{dllov}"
    );
    assert!(!logged.contains("winetricks"), "no winetricks at launch");
    // The prefix: outside the bundle, localized, the game a writable clone.
    assert!(
        prefix
            .join("drive_c/windows/syswow64/d3dx9_43.dll")
            .is_file()
    );
    let link = prefix.join("drive_c/GOG/Pharaoh Gold");
    assert_eq!(
        std::fs::read_link(&link).unwrap(),
        std::path::Path::new("../../../game")
    );
    assert!(link.join("ddraw.dll").is_file());
    std::fs::write(link.join("save.sav"), b"saved").expect("the game dir is writable");
    let drives: Vec<_> = std::fs::read_dir(prefix.join("dosdevices"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(drives, [std::ffi::OsString::from("c:")]);
    let users = prefix.join("drive_c/users");
    for e in std::fs::read_dir(&users).unwrap().flatten() {
        let docs = e.path().join("Documents");
        if docs.symlink_metadata().is_ok() {
            assert!(!docs.symlink_metadata().unwrap().is_symlink(), "{docs:?}");
        }
    }
    let marker = std::fs::read_to_string(game.join("portable")).unwrap();
    let stamp = macapp::launch::stamp(raw.as_bytes(), None);
    assert!(marker.contains(&format!("stamp={stamp}")), "{marker}");
    assert_eq!(before, tree_digest(&app), "the bundle is unchanged");

    // Second launch: set up already, so only the game runs.
    let logged = launch();
    assert!(!logged.contains("wineboot"), "{logged}");
    assert!(!logged.contains("reg add"), "{logged}");
    assert!(logged.contains(r"C:\GOG\Pharaoh Gold\Game.exe"), "{logged}");
    assert_eq!(std::fs::read(link.join("save.sav")).unwrap(), b"saved");
    assert_eq!(before, tree_digest(&app), "still unchanged");

    // gogo on the player's Mac: doctor checks it as portable (by bundle and
    // by gogid), and nothing retargets it.
    unsafe { std::env::set_var("GOGO_HOME", &state) };
    let host = macapp::doctor::Host {
        codesign: None,
        rosetta: None,
        logs: player.join("Library/Logs/gogo"),
    };
    for target in [app.to_string_lossy().into_owned(), gogid.to_string()] {
        let report = macapp::doctor::doctor(
            &target,
            &macapp::doctor::DoctorOptions {
                host: host.clone(),
                stop_leftovers: false,
            },
        )
        .unwrap();
        let bad: Vec<_> = report
            .findings
            .iter()
            .filter(|f| f.level != macapp::doctor::Level::Ok)
            .collect();
        assert!(bad.is_empty(), "{target}: {bad:?}");
        let msg = |check: &str| {
            report
                .findings
                .iter()
                .find(|f| f.check == check)
                .map(|f| f.message.clone())
                .unwrap_or_default()
        };
        assert_eq!(msg("stamp"), "prefix set up from this bundle");
        assert!(
            msg("runtime").contains("wine-9.0-fake"),
            "{}",
            msg("runtime")
        );
        assert!(msg("renderer").contains("ddraw.dll"), "{}", msg("renderer"));
        assert!(msg("compat").contains("portable"), "{}", msg("compat"));
    }
    let refused = |e: macapp::MacAppError| {
        let s = e.to_string();
        assert!(s.contains("is a portable bundle"), "{s}");
        assert!(s.contains("rebuild it"), "{s}");
    };
    refused(macapp::setup::retarget(gogid, &[("renderer", Some("wined3d"))]).unwrap_err());
    refused(macapp::setup::next_renderer(gogid, true).unwrap_err());
    refused(macapp::setup::setup(gogid, Some(&app)).unwrap_err());
    assert!(
        !state.join(format!("compat/{gogid}.toml")).exists(),
        "a refused retarget writes no L4"
    );

    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("WINETRICKS");
        std::env::remove_var("GOGO_CNC_DDRAW_DIR");
    }
    drop(guard);
}

/// `winecx26` in the store with `libMVK.dylib`, plus renderers (`id/version`), as
/// fakes that log to `log`.
fn vulkan_store(home: &std::path::Path, log: &std::path::Path, renderers: &[&str]) {
    let base = home.join("runtimes/winecx26/1");
    fake_runtime(&base.join("engine"), log);
    for arch in ["x86_64-windows", "i386-windows", "x86_64-unix"] {
        std::fs::create_dir_all(base.join("engine/lib/wine").join(arch)).unwrap();
    }
    std::fs::create_dir_all(base.join("Frameworks")).unwrap();
    std::fs::write(base.join("Frameworks/libMVK.dylib"), "mvk").unwrap();
    let m = |id: &str, version: &str, entry_rel: &str| macapp::store::ManifestEntry {
        id: id.into(),
        version: version.into(),
        sha256: "0".into(),
        fetched_at: "2026-10-23T00:00:00Z".into(),
        upstream_url: "http://x".into(),
        entry_rel: entry_rel.into(),
        bytes: 1,
        path: None,
    };
    macapp::store::save_manifest(&[m("winecx26", "1", "engine/bin/wine")]).unwrap();
    let renderers: Vec<_> = renderers
        .iter()
        .map(|r| r.split_once('/').unwrap())
        .map(|(id, version)| {
            let m = m(id, version, "wine/x86_64-unix/payload.so");
            let payload = macapp::store::tree_root(&m).join(&m.entry_rel);
            std::fs::create_dir_all(payload.parent().unwrap()).unwrap();
            std::fs::write(payload, id).unwrap();
            m
        })
        .collect();
    macapp::store::save_renderer_manifest(&renderers).unwrap();
}

fn vulkan_opts(
    tmp: &std::path::Path,
    tree: std::path::PathBuf,
    renderer: macapp::RendererChoice,
) -> MacAppOptions {
    MacAppOptions {
        installer: None,
        game_tree: Some(tree),
        name: None,
        mode: RuntimeMode::Catalog("winecx26".into()),
        runtime_path: None,
        out_dir: tmp.join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer,
        portable: false,
        gogo_path: Some(tmp.join("no-such-gogo")),
        library: None,
    }
}

/// Run a bundle's launcher with a clean env plus `extra`; the lines of the fake
/// Wine's log that start with `prefix`.
fn launch_and_grep(
    app: &std::path::Path,
    home: &std::path::Path,
    log: &std::path::Path,
    extra: &[(&str, &str)],
    prefix: &str,
) -> Vec<String> {
    std::fs::write(log, "").unwrap();
    let name = app.file_stem().unwrap();
    let out = std::process::Command::new(app.join("Contents/MacOS").join(name))
        .env_clear()
        .env("HOME", home)
        .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
        .env("GOGO_LAUNCHER_NO_DIALOG", "1")
        .envs(extra.iter().copied())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    std::fs::read_to_string(log)
        .unwrap()
        .lines()
        .filter_map(|l| l.strip_prefix(prefix))
        .map(str::to_string)
        .collect()
}

/// #1194: a game that imports `vulkan-1.dll` gets the MoltenVK driver, unless the
/// user's own variables say otherwise, an empty one included.
#[test]
fn a_vulkan_game_gets_the_driver_and_the_users_variables_win() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let (home, log) = (tmp.path().join("home"), tmp.path().join("wine.log"));
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    vulkan_store(&home, &log, &[]);
    let gogid = "1000001194";
    let tree = depot_game(tmp.path(), gogid, "Vk Game", true, &["vulkan-1.dll"]);
    let opts = vulkan_opts(tmp.path(), tree, macapp::RendererChoice::Auto);
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    let mut said = Vec::new();
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |ev| {
        if let ProgressEvent::RecipeStep { verb } = ev {
            said.push(verb.clone());
        }
    })
    .expect("execute");
    assert!(
        said.contains(&"Vulkan driver on: Game.exe imports vulkan-1.dll".to_string()),
        "{said:?}"
    );

    let app = tmp.path().join("out/Vk Game.app");
    let driver = home.join("runtimes/winecx26/1/Frameworks/MoltenVK_icd.json");
    assert!(driver.is_file());
    let vk = |extra: &[(&str, &str)]| launch_and_grep(&app, &home, &log, extra, "VKENV:");
    let ours = format!("VK_DRIVER_FILES={}", driver.display());
    assert_eq!(vk(&[]), ["MVK_CONFIG_LOG_LEVEL=1", ours.as_str()]);
    assert_eq!(
        vk(&[("MVK_CONFIG_LOG_LEVEL", "3")]),
        ["MVK_CONFIG_LOG_LEVEL=3", ours.as_str()]
    );
    // From the environment, whichever of the loader's three it is.
    for (k, v) in [
        ("VK_DRIVER_FILES", "/mine.json"),
        ("VK_DRIVER_FILES", ""),
        ("VK_ICD_FILENAMES", "/mine.json"),
        ("VK_ADD_DRIVER_FILES", "/mine.json"),
    ] {
        assert_eq!(vk(&[(k, v)]), [format!("{k}={v}")]);
    }
    std::fs::create_dir_all(home.join("compat")).unwrap();
    // The same through the game's override file, and the switch.
    let set = |table: &str| {
        std::fs::write(home.join(format!("compat/{gogid}.toml")), on_this_os(table)).unwrap();
        macapp::setup::setup(gogid, None).unwrap()
    };
    set("env = { VK_DRIVER_FILES = \"\" }\n");
    assert_eq!(vk(&[]), ["VK_DRIVER_FILES="]);
    let out = set("vulkan = false\n");
    assert!(
        out.notes
            .iter()
            .any(|n| n.starts_with("Vulkan driver off: `vulkan = false`")),
        "{:?}",
        out.notes
    );
    // Nor can the launcher's own variable be set from outside. Set-up from
    // before #1194 wrote a state file without it.
    let conf = home.join(format!("games/{gogid}/launch.conf"));
    let old = std::fs::read_to_string(&conf).unwrap();
    assert!(old.contains("VULKAN=''\n"), "{old}");
    std::fs::write(&conf, old.replace("VULKAN=''\n", "")).unwrap();
    assert!(vk(&[("VULKAN", "1")]).is_empty());
    // The user's variable beats the switch.
    set("vulkan = true\nenv = { VK_DRIVER_FILES = \"/mine.json\" }\n");
    assert_eq!(vk(&[]), ["VK_DRIVER_FILES=/mine.json"]);
    // An app built before the launcher knew the driver: set-up says so.
    let launcher = app.join("Contents/MacOS/Vk Game");
    let script = std::fs::read_to_string(&launcher).unwrap();
    std::fs::write(&launcher, script.replace("MoltenVK_icd.json", "none.json")).unwrap();
    let out = set("");
    assert!(
        out.notes
            .iter()
            .any(|n| n.starts_with("Vulkan driver on: ") && n.ends_with("rebuild the app")),
        "{:?}",
        out.notes
    );
    std::fs::write(&launcher, script).unwrap();
    // A driver file that is gone: the game still starts, without the variables.
    set("");
    std::fs::remove_file(&driver).unwrap();
    assert!(vk(&[]).is_empty());
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #797: the environment the desktop app shows of a Mac game is the one its launcher
/// starts Wine with, the user's own values and a portable app included.
#[test]
fn the_environment_shown_is_what_the_launcher_sets() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let player = tmp.path().join("player");
    // Where a portable launcher keeps its state, and here every other one too.
    let home = player.join("Library/Application Support/gogo");
    let log = tmp.path().join("wine.log");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    vulkan_store(&home, &log, &[]);

    let same = |app: &std::path::Path, gogid: &str, refused: &[&str]| {
        let all = launch_and_grep(app, &player, &log, &[("FAKE_ENV", "1")], "ALL:");
        let mut got: std::collections::BTreeMap<_, _> =
            all.iter().map(|l| l.split_once('=').unwrap()).collect();
        for name in ["_", "FAKE_ENV", "GOGO_LAUNCHER_NO_DIALOG", "OLDPWD"] {
            got.remove(name);
        }
        for name in ["HOME", "PATH", "PWD", "SHLVL"] {
            got.remove(name).unwrap();
        }
        let vars = macapp::on_disk::env(gogid).unwrap().unwrap();
        let mut shown: std::collections::BTreeMap<_, _> = vars
            .iter()
            .map(|v| (&*v.name, v.value.as_deref().unwrap()))
            .collect();
        for name in refused {
            assert!(shown.remove(name).is_some(), "{name}");
        }
        // macOS strips it when the fake's /bin/sh starts, unless system integrity
        // protection is off (CI).
        let dylibs = "DYLD_FALLBACK_LIBRARY_PATH";
        let theirs = shown.remove(dylibs).unwrap();
        if let Some(value) = got.remove(dylibs) {
            assert_eq!(theirs, value);
        }
        assert_eq!(shown, got);
        shown.len()
    };

    let gogid = "1000000797";
    let tree = depot_game(tmp.path(), gogid, "Env Game", true, &["vulkan-1.dll"]);
    let opts = vulkan_opts(tmp.path(), tree, macapp::RendererChoice::Auto);
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");
    let app = tmp.path().join("out/Env Game.app");
    let set = |table: &str| {
        std::fs::create_dir_all(home.join("compat")).unwrap();
        std::fs::write(home.join(format!("compat/{gogid}.toml")), on_this_os(table)).unwrap();
        macapp::setup::setup(gogid, None).unwrap();
    };
    assert_eq!(same(&app, gogid, &[]), 3);
    set("dll_overrides = { ddraw = \"n,b\", dsound = \"b\" }\n\
         env = { PLAIN = \"it's = a 'b'\", EMPTY = \"\", MVK_CONFIG_LOG_LEVEL = \"3\" }\n");
    assert_eq!(same(&app, gogid, &[]), 6);
    let mine = tmp.path().join("mine");
    std::os::unix::fs::symlink(home.join(format!("games/{gogid}/prefix")), &mine).unwrap();
    set(&format!(
        "dll_overrides = {{ ddraw = \"n,b\" }}\nenv = {{ WINEPREFIX = \"{}\", \
         WINEDLLOVERRIDES = \"mine=n\", VK_ICD_FILENAMES = \"\" }}\n",
        mine.display()
    ));
    assert_eq!(same(&app, gogid, &[]), 3);
    // The launcher's shell refuses the name, so the game doesn't get it.
    set("env = { \"my.name\" = \"1\", PLAIN = \"1\" }\n");
    assert_eq!(same(&app, gogid, &["my.name"]), 4);
    // The driver file is gone.
    set("");
    let driver = home.join("runtimes/winecx26/1/Frameworks/MoltenVK_icd.json");
    std::fs::remove_file(&driver).unwrap();
    assert_eq!(same(&app, gogid, &[]), 1);
    // An app built before the launcher knew the driver.
    set("");
    assert!(driver.is_file());
    let launcher = app.join("Contents/MacOS/Env Game");
    let script = std::fs::read_to_string(&launcher).unwrap();
    std::fs::write(&launcher, script.replace("MoltenVK_icd.json", "none.json")).unwrap();
    assert_eq!(same(&app, gogid, &[]), 1);

    let gogid = "1000000798";
    let tree = depot_game(tmp.path(), gogid, "Env Portable", true, &["vulkan-1.dll"]);
    let mut opts = vulkan_opts(tmp.path(), tree, macapp::RendererChoice::Auto);
    opts.portable = true;
    opts.gogo_path = None;
    set("");
    std::fs::write(
        home.join(format!("compat/{gogid}.toml")),
        on_this_os("dll_overrides = { ddraw = \"n,b\" }\nenv = { PLAIN = \"1\" }\n"),
    )
    .unwrap();
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");
    let app = tmp.path().join("out/Env Portable.app");
    launch_and_grep(&app, &player, &log, &[], "ALL:");
    assert_eq!(same(&app, gogid, &[]), 5);

    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #1194: for a game on DXMT or D3DMetal nothing changes, neither the variables
/// Wine starts with nor the runtime's files.
#[test]
fn a_direct3d_game_starts_with_the_same_environment() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let (home, log) = (tmp.path().join("home"), tmp.path().join("wine.log"));
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    let refs = [macapp::Renderer::Dxmt, macapp::Renderer::D3dMetal].map(|r| r.default_ref());
    vulkan_store(&home, &log, &[&refs[0], &refs[1]]);
    // This test's own config: without it set-up falls back to wined3d.
    std::fs::write(home.join("config.toml"), "[mac_app]\nd3dmetal = \"yes\"\n").unwrap();
    for (gogid, name, renderer, dll) in [
        ("1000001195", "Dxmt Game", &refs[0], "d3d11.dll"),
        ("1000001196", "Metal Game", &refs[1], "d3d12.dll"),
    ] {
        let tree = depot_game(tmp.path(), gogid, name, true, &[dll]);
        let opts = vulkan_opts(tmp.path(), tree, macapp::RendererChoice::Auto);
        let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
        macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");
        macapp::compat::set_user_keys(gogid, &[("renderer", Some(renderer))]).unwrap();
        let out = macapp::setup::setup(gogid, None).unwrap();
        assert_eq!(&out.state.renderer, renderer, "{:?}", out.warnings);
        let app = tmp.path().join(format!("out/{name}.app"));
        let vars = launch_and_grep(&app, &home, &log, &[], "VARS:");
        // The launcher sets the dylib path too. macOS strips it when the fake's
        // /bin/sh starts, unless system integrity protection is off (CI).
        let dylibs = format!(
            "DYLD_FALLBACK_LIBRARY_PATH={}/runtimes/{}/Frameworks ",
            home.display(),
            out.state.runtime
        );
        let vars: Vec<&str> = vars
            .iter()
            .map(|v| v.strip_prefix(&dylibs).unwrap_or(v))
            .collect();
        assert_eq!(
            vars,
            ["GOGO_LAUNCHER_NO_DIALOG HOME PATH PWD SHLVL WINEPREFIX _ "],
            "{name}"
        );
    }
    assert!(
        !home
            .join("runtimes/winecx26/1/Frameworks/MoltenVK_icd.json")
            .exists()
    );
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// #1194: a portable bundle carries the driver file and turns it on itself.
#[test]
fn a_portable_vulkan_bundle_carries_the_driver() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let (home, log) = (tmp.path().join("home"), tmp.path().join("wine.log"));
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("GOGO_HOME", &home) };
    vulkan_store(&home, &log, &[]);
    for (gogid, name, dll, on) in [
        ("1000001197", "Vk Portable", "vulkan-1.dll", true),
        ("1000001198", "Gl Portable", "opengl32.dll", false),
    ] {
        let tree = depot_game(tmp.path(), gogid, name, true, &[dll]);
        let mut opts = vulkan_opts(tmp.path(), tree, macapp::RendererChoice::Auto);
        opts.portable = true;
        opts.gogo_path = None;
        let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
        macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");
        let app = tmp.path().join(format!("out/{name}.app"));
        let driver = app.join("Contents/Resources/wine-frameworks/MoltenVK_icd.json");
        assert_eq!(driver.is_file(), on, "{name}");
        let player = tmp.path().join("player");
        let vk = launch_and_grep(&app, &player, &log, &[], "VKENV:");
        if on {
            let ours = format!("VK_DRIVER_FILES={}", driver.display());
            assert_eq!(vk, ["MVK_CONFIG_LOG_LEVEL=1", ours.as_str()]);
        } else {
            assert!(vk.is_empty(), "{vk:?}");
        }
    }
    unsafe { std::env::remove_var("GOGO_HOME") };
    drop(guard);
}

/// The installer-lane fake: `setup_<name>.exe` in its own dir.
fn fake_installer(tmp: &std::path::Path, name: &str) -> std::path::PathBuf {
    let dir = tmp.join("installers");
    std::fs::create_dir_all(&dir).unwrap();
    let installer = dir.join(name);
    std::fs::write(&installer, b"MZ fake").unwrap();
    installer
}

/// `opts` for a v2 (not portable) build from an offline installer.
fn installer_opts(tmp: &std::path::Path, installer: std::path::PathBuf) -> MacAppOptions {
    let runtime_dir = tmp.join("runtime");
    fake_runtime(&runtime_dir, &tmp.join("wine.log"));
    MacAppOptions {
        installer: Some(installer),
        game_tree: None,
        name: Some("Test Game".into()),
        mode: RuntimeMode::Path,
        runtime_path: Some(runtime_dir),
        out_dir: tmp.join("out"),
        overwrite: true,
        recipe: Default::default(),
        runtime_menu: false,
        runtime_version: None,
        lutris_base: None,
        renderer: macapp::RendererChoice::Auto,
        portable: false,
        gogo_path: Some(tmp.join("gogo")),
        library: None,
    }
}

#[test]
fn installer_lane_keeps_its_logs_and_records_the_lane() {
    // #56: the installer runs with Inno's /LOG and Wine's output in a file,
    // both kept in games/<gogid>/install/; the bundle says it came from the
    // installer, so a depot-only compat status doesn't apply to it.
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let home = t.join("home");
    let compat_dir = t.join("compat");
    std::fs::create_dir_all(&compat_dir).unwrap();
    let entry = |lane: &str| {
        "source = \"gogo-vm\"\n".to_string()
            + &on_this_os(&format!(
                "status = \"broken\"\nlane = \"{lane}\"\nnotes = \"asks for the CD\"\n\
                 tested = [{{ runtime = \"winecx/24.0.7_7\", compositor = {{ name = \"macos\", version = \"27.0.1\" }}, gpu_driver = {{ vendor = \"apple\", version = \"27.0.1\" }} }}]\n"
            ))
    };
    std::fs::write(compat_dir.join("1.toml"), entry("depot")).unwrap();
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CONFIG", t.join("config.toml"));
        std::env::set_var("GOGO_COMPAT_DIR", &compat_dir);
    }
    let opts = installer_opts(t, fake_installer(t, "setup_testgame_1.0.exe"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).expect("execute");

    let logs = home.join("games/1").join(macapp::INSTALL_LOGS);
    let inno = std::fs::read_to_string(logs.join("inno.log")).unwrap();
    assert!(inno.starts_with("Log opened."), "{inno}");
    let wine = std::fs::read_to_string(logs.join("wine.log")).unwrap();
    assert!(wine.contains("fake inno stderr"), "{wine}");
    let left: Vec<_> = std::fs::read_dir(home.join("games"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name())
        .collect();
    assert_eq!(left, [std::ffi::OsString::from("1")], "staging dir left");

    let toml =
        std::fs::read_to_string(t.join("out/Test Game.app/Contents/Resources/gogo-launch.toml"))
            .unwrap();
    assert!(toml.contains("lane = \"installer\""), "{toml}");

    let compat = |host: &macapp::doctor::Host| {
        let r = macapp::doctor::doctor(
            "1",
            &macapp::doctor::DoctorOptions {
                host: host.clone(),
                stop_leftovers: false,
            },
        )
        .unwrap();
        let f = r
            .findings
            .into_iter()
            .find(|f| f.check == "compat")
            .unwrap();
        (f.level, f.message)
    };
    let host = doctor_host(t, true);
    assert_eq!(
        compat(&host),
        (
            macapp::doctor::Level::Ok,
            "untested from the offline installer (the depot build: known broken: \
             asks for the CD)"
                .to_string()
        )
    );
    std::fs::write(compat_dir.join("1.toml"), entry("installer")).unwrap();
    assert_eq!(
        compat(&host),
        (
            macapp::doctor::Level::Warn,
            "known broken: asks for the CD".to_string()
        )
    );

    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("GOGO_CONFIG");
        std::env::remove_var("GOGO_COMPAT_DIR");
    }
    drop(guard);
}

#[test]
fn installer_failure_reports_the_inno_log() {
    // #56: a failing installer names its log dir and quotes Inno's last
    // lines, which say what failed (the exit code alone never did).
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let home = t.join("home");
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CONFIG", t.join("config.toml"));
    }
    let opts = installer_opts(t, fake_installer(t, "setup_fail_inno.exe"));
    let plan = macapp::plan(&opts, None, &mut |_| {}).expect("plan");
    let err = macapp::execute(&plan, CodesignPolicy::Skip, &mut |_| {}).unwrap_err();
    let gogo::macapp::MacAppError::InstallerFailed {
        exit, logs, tail, ..
    } = &err
    else {
        panic!("{err}");
    };
    assert_eq!(*exit, 1);
    assert_eq!(logs, &plan.state.root.join(macapp::INSTALL_LOGS));
    assert!(logs.join("wine.log").is_file());
    assert!(
        tail.ends_with("Exception message:\nFake failure in the [Code] section."),
        "{tail}"
    );
    let msg = err.to_string();
    assert!(msg.contains("installer exited 1"), "{msg}");
    assert!(msg.contains(&logs.display().to_string()), "{msg}");
    assert!(
        msg.ends_with(&format!("\nlast lines of the Inno log:\n{tail}")),
        "{msg}"
    );

    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("GOGO_CONFIG");
    }
    drop(guard);
}

/// What the desktop app's [`macapp::doctor::check`] says of the game of
/// [`doctor_game`], programs stopped after `secs`: each finding by its check.
fn app_check(
    host: &macapp::doctor::Host,
    secs: u64,
) -> std::collections::BTreeMap<&'static str, (macapp::doctor::Level, String)> {
    let limit = std::time::Duration::from_secs(secs);
    let limits = macapp::doctor::Limits {
        codesign: limit,
        wine: limit,
    };
    let r = macapp::doctor::check("1000000001", host, limits).unwrap();
    r.findings
        .into_iter()
        .map(|f| (f.check, (f.level, f.message)))
        .collect()
}

/// A scratch home with [`doctor_game`] in it, for the tests of [`app_check`]: the
/// scratch dir, the home, the app and a host.
fn app_check_game(
    t: &std::path::Path,
) -> (std::path::PathBuf, std::path::PathBuf, macapp::doctor::Host) {
    let home = t.join("home");
    // SAFETY: env mutation under the caller's ENV_LOCK.
    unsafe {
        std::env::set_var("GOGO_HOME", &home);
        std::env::set_var("GOGO_CONFIG", t.join("config.toml"));
        std::env::remove_var("GOGO_COMPAT_DIR");
        std::env::set_var(
            "GOGO_TEST_APPLICATIONS",
            std::env::join_paths([t.join("apps"), t.join("own-apps")]).unwrap(),
        );
    }
    let app = doctor_game(t, &home);
    (home, app, doctor_host(t, true))
}

fn app_check_done(guard: std::sync::MutexGuard<'_, ()>) {
    // SAFETY: env mutation under ENV_LOCK.
    unsafe {
        std::env::remove_var("GOGO_HOME");
        std::env::remove_var("GOGO_CONFIG");
        std::env::remove_var("GOGO_TEST_APPLICATIONS");
        std::env::remove_var("WINEPREFIX");
    }
    drop(guard);
}

/// #797: the desktop app's check finds what the command does, changes nothing and gives
/// Wine no prefix.
#[test]
fn the_apps_check_reads_only_and_says_no_place_of_the_app() {
    use macapp::doctor::Level;
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let (home, app, host) = app_check_game(t);
    // As if the app itself had been started with one.
    // SAFETY: env mutation under ENV_LOCK.
    unsafe { std::env::set_var("WINEPREFIX", t.join("not-a-prefix")) };
    std::fs::remove_file(t.join("wine.log")).unwrap();
    let before = tree_digest(&home);

    let found = app_check(&host, 60);
    assert!(found.values().all(|(l, _)| *l == Level::Ok), "{found:#?}");
    assert_eq!(found.len(), 10, "{found:#?}");
    assert_eq!(found["bundle"].1, "Rebel.app (Rebel)");
    assert_eq!(tree_digest(&home), before);
    assert!(!t.join("not-a-prefix").exists());
    let log = std::fs::read_to_string(t.join("wine.log")).unwrap();
    assert!(log.starts_with("--version\nENV:\n"), "{log}");
    assert!(!log.contains("wineserver"), "{log}");

    // codesign names the app by its path.
    let bad = app_check(&doctor_host(t, false), 60);
    assert_eq!(
        bad["codesign"],
        (
            Level::Fail,
            "codesign --verify failed: Rebel.app: a sealed resource is missing or invalid".into()
        )
    );

    // An override that doesn't parse, with a secret on the bad line.
    let user = macapp::compat::user_path("1000000001");
    std::fs::create_dir_all(user.parent().unwrap()).unwrap();
    std::fs::write(&user, "[env]\nMY_TOKEN = \"CANARY\n").unwrap();
    let found = app_check(&host, 60);
    assert_eq!(found["compat"].0, Level::Fail);
    assert!(!format!("{found:?}").contains("CANARY"), "{found:#?}");
    std::fs::remove_file(&user).unwrap();

    // A run log longer than what is read of it, and one that is elsewhere.
    let logs = host.logs.join("1000000001");
    std::fs::create_dir_all(&logs).unwrap();
    let log = format!(
        "# started: then\n# ---\n{}# ---\n# exit: 53\n# duration: 1s\n",
        "noise\n".repeat(100_000)
    );
    std::fs::write(logs.join("20261023-120000-42.log"), &log).unwrap();
    let latest = logs.join("latest.log");
    std::os::unix::fs::symlink("20261023-120000-42.log", &latest).unwrap();
    assert_eq!(
        app_check(&host, 60)["log"],
        (Level::Warn, "last run (then) exited 53 after 1s".into())
    );
    std::fs::write(t.join("elsewhere.log"), &log).unwrap();
    std::fs::remove_file(&latest).unwrap();
    std::os::unix::fs::symlink(t.join("elsewhere.log"), &latest).unwrap();
    let elsewhere = &app_check(&host, 60)["log"].1;
    assert!(elsewhere.ends_with("unreadable"), "{elsewhere}");
    assert!(app.is_dir());

    app_check_done(guard);
}

/// #797: a program that takes too long is stopped, and its check is neither good nor bad.
#[test]
fn the_apps_check_stops_what_takes_too_long() {
    use macapp::doctor::Level;
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let (home, _, mut host) = app_check_game(t);
    let pids = t.join("pids");
    let slow = format!(
        "#!/bin/sh\necho $$ >> '{}'\nexec sleep 300\n",
        pids.display()
    );
    let codesign = t.join("codesign-slow");
    write_exec(&codesign, &slow);
    host.codesign = Some(codesign);
    write_exec(
        &home.join("runtimes/winecx/24.0.7_7/engine/bin/wine"),
        &slow,
    );

    let found = app_check(&host, 2);
    // DXMT needs the runtime: not checked either, so not good.
    let late: Vec<_> = found
        .iter()
        .filter(|(_, (l, _))| *l != Level::Ok)
        .map(|(check, (l, message))| (*check, *l, message.as_str()))
        .collect();
    assert_eq!(
        late,
        [
            (
                "codesign",
                Level::Warn,
                "not finished: `codesign --verify` took too long and was stopped"
            ),
            ("renderer", Level::Warn, "DXMT: not checked (no runtime)"),
            (
                "runtime",
                Level::Warn,
                "not finished: `wine --version` of winecx/24.0.7_7 took too long and was stopped"
            ),
        ]
    );
    let pids = std::fs::read_to_string(&pids).unwrap();
    assert_eq!(pids.lines().count(), 2);
    for pid in pids.lines() {
        let pid = rustix::process::Pid::from_raw(pid.parse().unwrap()).unwrap();
        assert!(rustix::process::test_kill_process(pid).is_err(), "{pid:?}");
    }

    app_check_done(guard);
}

/// #797: an app that isn't there, is there twice or can't be trusted is one failed check,
/// and nothing of it is run.
#[test]
fn the_apps_check_looks_only_into_an_app_play_would_start() {
    use macapp::doctor::Level;
    use std::os::unix::fs::PermissionsExt as _;
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let (home, app, host) = app_check_game(t);
    let bundle = |what: &str| {
        std::fs::write(t.join("wine.log"), "").unwrap();
        let found = app_check(&host, 60);
        let (level, message) = &found["bundle"];
        assert_eq!(*level, Level::Fail, "{what}: {message}");
        assert!(message.contains(what), "{what}: {message}");
        assert!(!message.contains('/'), "{message}");
        assert!(!found.contains_key("codesign"), "{found:#?}");
        assert!(!found.contains_key("runtime"), "{found:#?}");
        assert_eq!(std::fs::read_to_string(t.join("wine.log")).unwrap(), "");
    };

    let mode = |m| std::fs::set_permissions(&app, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o777);
    bundle("writable by anyone");
    mode(0o755);
    let toml = app.join("Contents/Resources/gogo-launch.toml");
    let good = std::fs::read(&toml).unwrap();
    std::fs::write(&toml, [&good[..], &[b'\n'; 2 << 20]].concat()).unwrap();
    bundle("can't be used");
    std::fs::remove_file(&toml).unwrap();
    std::fs::write(t.join("elsewhere.toml"), &good).unwrap();
    std::os::unix::fs::symlink(t.join("elsewhere.toml"), &toml).unwrap();
    bundle("a link");
    std::fs::remove_file(&toml).unwrap();
    std::fs::write(&toml, &good).unwrap();

    // Moved: found in one Applications folder, not chosen between two.
    for dir in ["apps", "own-apps"] {
        std::fs::create_dir_all(t.join(dir)).unwrap();
    }
    let (one, two) = (t.join("apps/Rebel.app"), t.join("own-apps/Rebel.app"));
    std::fs::rename(&app, &one).unwrap();
    assert_eq!(
        app_check(&host, 60)["bundle"],
        (Level::Ok, "Rebel.app (Rebel)".into())
    );
    let copied = std::process::Command::new("cp")
        .arg("-Rp")
        .args([&one, &two])
        .status()
        .unwrap();
    assert!(copied.success());
    bundle("in two places");
    std::fs::remove_dir_all(&two).unwrap();
    std::fs::rename(&one, t.join("aside")).unwrap();
    bundle("nor in an Applications folder");
    std::fs::rename(t.join("aside"), &app).unwrap();

    // A portable app whose config names a program outside it.
    let outside = home.join("runtimes/winecx/24.0.7_7/engine/bin/wine");
    let portable = format!(
        "{}\n[portable]\nwine = '{}'\ngame = \"game/Rebel\"\n",
        String::from_utf8(good.clone()).unwrap(),
        outside.display()
    );
    std::fs::write(&toml, portable).unwrap();
    std::fs::write(t.join("wine.log"), "").unwrap();
    assert_eq!(
        app_check(&host, 60)["runtime"],
        (Level::Fail, "the bundled Wine is not in the bundle".into())
    );
    assert_eq!(std::fs::read_to_string(t.join("wine.log")).unwrap(), "");
    std::fs::write(&toml, &good).unwrap();

    // Pipes nobody writes to, where the game's own files are looked for: with its exe
    // gone, the info files too. The check still ends.
    let game = home.join("games/1000000001/prefix/drive_c/GOG/Rebel");
    std::fs::remove_file(game.join("Game.exe")).unwrap();
    for pipe in ["ddraw.ini", "ddraw.dll", "goggame-0.info"] {
        let made = std::process::Command::new("mkfifo")
            .arg(game.join(pipe))
            .status()
            .unwrap();
        assert!(made.success());
    }
    assert_eq!(app_check(&host, 60)["bundle"].0, Level::Ok);

    // The game's state: a link isn't followed.
    let state = home.join("games/1000000001/state.toml");
    std::fs::rename(&state, t.join("state.toml")).unwrap();
    std::os::unix::fs::symlink(t.join("state.toml"), &state).unwrap();
    assert_eq!(app_check(&host, 60)["stamp"].0, Level::Fail);

    app_check_done(guard);
}

// — a rebuild deletes nothing of the player's (#1220) —

const STEPS: [&str; 15] = [
    "copying",
    "recorded",
    "carried",
    "folder",
    "old-aside",
    "new-in-place",
    "switched",
    "support",
    "put-back",
    "app",
    "old-app-aside",
    "app-in-place",
    "override",
    "override-announced",
    "override-written",
];

/// Whether a rebuild of a game of its own kind passes `step`.
fn passes(step: &str, installer: bool) -> bool {
    step != "folder"
        && !(installer && ["recorded", "carried", "support", "put-back"].contains(&step))
}

/// This process stands in for the game's launcher.
fn register_as_launcher(launchers: &std::path::Path) {
    let me = std::process::id().to_string();
    let start = std::process::Command::new("ps")
        .args(["-o", "lstart=", "-p", &me])
        .output()
        .unwrap();
    std::fs::create_dir_all(launchers).unwrap();
    std::fs::write(launchers.join(me), start.stdout).unwrap();
}

/// A game to rebuild again and again, from the depot or an installer.
struct Rebuilds {
    tmp: tempfile::TempDir,
    opts: MacAppOptions,
    /// `--out` and `--name` were both given.
    any: bool,
    /// What is in the depot cache was all downloaded there by gogo, before each build.
    downloads: bool,
    id: &'static str,
    _guard: std::sync::MutexGuard<'static, ()>,
}

impl Rebuilds {
    fn new(installer: bool) -> Rebuilds {
        let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: env mutation under ENV_LOCK.
        unsafe {
            std::env::set_var("GOGO_HOME", tmp.path().join("home"));
            std::env::remove_var("GOGO_TEST_REBUILD");
        }
        let mut opts = v2_opts(tmp.path(), &tmp.path().join("no-such-gogo"));
        let mut id = "1207659013";
        // Where gogo downloads it to.
        let depot = tmp.path().join("home/cache/depot").join(id);
        std::fs::create_dir_all(depot.parent().unwrap()).unwrap();
        std::fs::rename(tmp.path().join("depot"), &depot).unwrap();
        opts.game_tree = Some(depot.join("Treasure Adventure Game"));
        if installer {
            let setup = tmp.path().join("setup_test_1.0.exe");
            std::fs::write(&setup, b"MZ").unwrap();
            opts.game_tree = None;
            opts.installer = Some(setup);
            opts.name = Some("Treasure Adventure Game".into());
            id = "1";
        }
        Rebuilds {
            tmp,
            opts,
            any: false,
            downloads: true,
            id,
            _guard: guard,
        }
    }

    fn root(&self) -> std::path::PathBuf {
        self.tmp.path().join("home/games").join(self.id)
    }

    fn cache(&self) -> std::path::PathBuf {
        self.tmp.path().join("home/cache/depot/1207659013")
    }

    fn app(&self) -> std::path::PathBuf {
        self.opts.out_dir.join("Treasure Adventure Game.app")
    }

    fn journal(&self) -> std::path::PathBuf {
        macapp::rebuild::journal_path(self.id)
    }

    fn l4(&self) -> std::path::PathBuf {
        self.tmp
            .path()
            .join(format!("home/compat/{}.toml", self.id))
    }

    /// gogo downloads into the depot cache: `work` writes the files.
    fn download(&self, work: impl FnOnce()) {
        let cache = self.cache();
        let work = async {
            work();
            Ok::<_, ()>(())
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .build()
            .unwrap();
        rt.block_on(gogo::gog::depot::written(&cache, cache.parent(), work))
            .unwrap();
        gogo::gog::depot::write_record(&cache, "1", "en-US", &[]).unwrap();
    }

    /// All that is in the depot cache now was downloaded there.
    fn downloaded(&self) {
        let away = self.tmp.path().join("cache-away");
        std::fs::rename(self.cache(), &away).unwrap();
        self.download(|| std::fs::rename(&away, self.cache()).unwrap());
    }

    /// Build, stopped `at` (`fail:<step>`, `kill:<step>`, or not): the result and
    /// what it said.
    fn build(&self, at: &str) -> (Result<u64, String>, String) {
        if self.downloads {
            self.downloaded();
        }
        // SAFETY: env mutation under ENV_LOCK, held by `self`.
        unsafe { std::env::set_var("GOGO_TEST_REBUILD", at) };
        let said = std::sync::Mutex::new(String::new());
        let mut emit = |ev: &ProgressEvent| {
            if let ProgressEvent::Warn { message } = ev {
                said.lock().unwrap().push_str(&format!("{message}\n"));
            }
        };
        let out = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let mut plan = macapp::plan(&self.opts, None, &mut emit)?;
            plan.replace_any = self.any;
            macapp::execute(&plan, CodesignPolicy::Skip, &mut emit)
        }));
        unsafe { std::env::remove_var("GOGO_TEST_REBUILD") };
        let out = match out {
            Ok(r) => r.map_err(|e| e.to_string()),
            Err(_) => Err("killed".into()),
        };
        (out, said.into_inner().unwrap())
    }

    /// No journal, no half-made copy and no hidden app is left.
    fn assert_settled(&self) {
        assert!(!self.journal().exists(), "the journal is left");
        for dir in [self.root(), self.opts.out_dir.clone()] {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                assert!(
                    !name.contains(".new") && !name.contains(".gogo-"),
                    "{name} is left"
                );
            }
        }
    }

    /// Every file named `name` under the game's dir, with links not followed.
    fn find(&self, name: &str) -> Vec<std::path::PathBuf> {
        let mut out = Vec::new();
        let mut stack = vec![self.root()];
        while let Some(dir) = stack.pop() {
            for e in std::fs::read_dir(dir).unwrap().flatten() {
                match e.file_type().unwrap() {
                    t if t.is_dir() => stack.push(e.path()),
                    t if t.is_file() && e.file_name() == name => out.push(e.path()),
                    _ => {}
                }
            }
        }
        out
    }

    /// Where the game's own folder is, and a save in the prefix.
    fn folders(&self) -> [std::path::PathBuf; 2] {
        let prefix = self.root().join("prefix/drive_c");
        match self.opts.installer {
            Some(_) => [prefix.join("GOG/treasure-adventure-game"), prefix],
            None => [self.root().join("game"), prefix],
        }
    }
}

impl Drop for Rebuilds {
    fn drop(&mut self) {
        // SAFETY: env mutation under ENV_LOCK, still held.
        unsafe {
            std::env::remove_var("GOGO_HOME");
            std::env::remove_var("FAKE_SUPPORT");
            std::env::remove_var("GOGO_DOWNLOAD_DIR");
        }
    }
}

fn a_failed_rebuild_changes_nothing(installer: bool) {
    let mut r = Rebuilds::new(installer);
    r.build("").0.unwrap();
    let [game, prefix] = r.folders();
    std::fs::write(game.join("save.dat"), "mine").unwrap();
    std::fs::write(game.join("Game.exe"), "patched").unwrap();
    std::fs::write(prefix.join("save.dat"), "mine").unwrap();
    std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
    std::fs::write(r.l4(), on_this_os("renderer = \"dxmt\"\n")).unwrap();
    // The flag is written to the override file, which has to go back too.
    r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
    let look = || {
        (
            tree_digest(&r.app()),
            tree_digest(&game),
            std::fs::read(prefix.join("save.dat")).unwrap(),
            std::fs::read(r.root().join("state.toml")).unwrap(),
            std::fs::read(r.root().join("launch.conf")).unwrap(),
            std::fs::read(r.l4()).unwrap(),
        )
    };
    let before = look();
    for step in STEPS {
        if !passes(step, installer) {
            continue;
        }
        let (out, said) = r.build(&format!("fail:{step}"));
        assert_eq!(out.unwrap_err(), format!("stopped at {step}"));
        assert!(look() == before, "{step}: {said}");
        assert!(
            said.contains("the rebuild failed: the old app and game files are back in place"),
            "{step}: {said}"
        );
        r.assert_settled();
        // A copy that was in place may have been played: kept and named.
        for p in macapp::rebuild::kept(&r.root()) {
            assert!(said.contains(&*p.to_string_lossy()), "{step}: {said}");
        }
    }
}

#[test]
fn a_failed_depot_rebuild_changes_nothing() {
    a_failed_rebuild_changes_nothing(false);
}

#[test]
fn a_failed_installer_rebuild_changes_nothing() {
    a_failed_rebuild_changes_nothing(true);
}

fn a_killed_rebuild_loses_no_save(installer: bool) {
    let mut r = Rebuilds::new(installer);
    r.build("").0.unwrap();
    std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
    let l4 = on_this_os("renderer = \"dxmt\"\n");
    let mut saves = 0;
    for step in STEPS {
        if !passes(step, installer) {
            continue;
        }
        std::fs::write(r.l4(), &l4).unwrap();
        let [game, prefix] = r.folders();
        std::fs::write(game.join(format!("before-{step}")), "mine").unwrap();
        std::fs::write(prefix.join(format!("before-{step}")), "mine").unwrap();
        r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
        assert_eq!(r.build(&format!("kill:{step}")).0.unwrap_err(), "killed");
        // Played before the next run; a launch makes what a kill left missing.
        let live = if installer { &prefix } else { &game };
        std::fs::create_dir_all(live).unwrap();
        std::fs::write(live.join(format!("after-{step}")), "mine").unwrap();
        // What the next run settles first, itself killed on the way once.
        let old_app = r.app().is_dir().then(|| tree_digest(&r.app()));
        let failed = || {
            let kept = macapp::rebuild::kept(&r.root());
            kept.iter()
                .filter(|p| p.to_string_lossy().contains(".failed-"))
                .count()
        };
        let had = failed();
        assert_eq!(r.build("kill:recovering").0.unwrap_err(), "killed");
        assert_eq!(r.build("kill:started").0.unwrap_err(), "killed");
        let placed = matches!(
            step,
            "app-in-place" | "override" | "override-announced" | "override-written"
        );
        if installer && !placed {
            assert!(prefix.join(format!("before-{step}")).is_file(), "{step}");
            // The new prefix is kept too, and here so is the one made after the kill.
            let new = if step == "old-aside" { 2 } else { 1 };
            assert_eq!(failed() - had, new, "{step}");
        }
        let app = tree_digest(&r.app());
        assert!(old_app.is_none_or(|old| old == app), "{step}");
        // Without the flag: the override is the player's again.
        r.opts.renderer = macapp::RendererChoice::Auto;
        let (out, said) = r.build("");
        out.unwrap_or_else(|e| panic!("{step}: {e}\n{said}"));
        assert_eq!(std::fs::read_to_string(r.l4()).unwrap(), l4, "{step}");
        r.assert_settled();
        saves += 1;
        // Every save so far is in a folder the output names, or still in use.
        let all: Vec<_> = STEPS
            .iter()
            .flat_map(|s| r.find(&format!("before-{s}")))
            .collect();
        if installer {
            assert_eq!(all.len(), 2 * saves, "{step}: {all:?}");
            assert_eq!(r.find(&format!("after-{step}")).len(), 1);
        } else {
            // Every one so far is in the game itself. Only what was saved where the kill
            // left no game is beside it.
            let done = STEPS.iter().filter(|s| passes(s, false)).take(saves);
            for s in done {
                assert!(game.join(format!("before-{s}")).is_file(), "{step}: {s}");
                let after = game.join(format!("after-{s}")).is_file();
                assert_eq!(after, *s != "old-aside", "{step}: {s}");
            }
            assert!(!r.find(&format!("after-{step}")).is_empty());
        }
        let named = macapp::rebuild::kept(&r.root());
        for p in &named {
            assert!(said.contains(&*p.to_string_lossy()), "{step}: {said}");
        }
        for save in all {
            assert!(
                named.iter().any(|k| save.starts_with(k))
                    || save.starts_with(r.root().join("prefix"))
                    || (!installer && save.starts_with(&game)),
                "{step}: {} isn't named",
                save.display()
            );
        }
    }
}

#[test]
fn a_killed_depot_rebuild_loses_no_save() {
    a_killed_rebuild_loses_no_save(false);
}

#[test]
fn a_killed_installer_rebuild_loses_no_save() {
    a_killed_rebuild_loses_no_save(true);
}

#[test]
fn a_depot_rebuild_keeps_an_installers_folder_and_every_old_version() {
    let r = Rebuilds::new(false);
    let gog = r.root().join("prefix/drive_c/GOG");
    let link = gog.join("Treasure Adventure Game");
    std::fs::create_dir_all(r.root().join("prefix/dosdevices")).unwrap();
    // As an installer's build left it: its game in the prefix, under this name and
    // another, and no `game/`.
    for dir in [&link, &gog.join("treasure")] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("save.dat"), "mine").unwrap();
    }
    for step in ["folder", "new-in-place"] {
        assert!(r.build(&format!("fail:{step}")).0.is_err());
        assert!(
            !link.is_symlink() && link.join("save.dat").is_file(),
            "{step}"
        );
    }
    // Also when setup is killed on the way back, and a build comes next.
    for step in ["back-folder", "back-files"] {
        r.build("kill:switched").0.unwrap_err();
        assert_eq!(r.set_up(&format!("kill:{step}")).unwrap_err(), "killed");
        r.build("fail:copying").0.unwrap_err();
        assert!(
            !link.is_symlink() && link.join("save.dat").is_file(),
            "{step}"
        );
        // The stopped build's, for the next round.
        let _ = std::fs::remove_dir_all(r.root().join("game"));
    }
    // Setup brings it back too.
    for step in ["folder", "switched"] {
        r.build(&format!("kill:{step}")).0.unwrap_err();
        assert!(!link.join("save.dat").is_file());
        r.set_up("").unwrap_err();
        assert!(
            !link.is_symlink() && link.join("save.dat").is_file(),
            "{step}"
        );
        assert!(!r.journal().exists() && !r.root().join("game").exists());
    }
    r.build("kill:folder").0.unwrap_err();
    r.build("fail:copying").0.unwrap_err();
    assert!(!link.is_symlink() && link.join("save.dat").is_file());

    let (out, said) = r.build("");
    out.unwrap();
    assert!(link.is_symlink());
    assert_eq!(r.find("save.dat").len(), 2);
    assert!(said.contains("Treasure Adventure Game.old-"), "{said}");
    assert!(said.contains("copy those saves by hand into"), "{said}");
    assert!(
        said.contains("GOG/treasure is from an earlier install"),
        "{said}"
    );
    // A second and a third rebuild: the first one's old files are still named.
    std::fs::write(r.root().join("game/first.dat"), "mine").unwrap();
    // Without a record nothing is deleted from them.
    std::fs::remove_file(r.game(".gogo-files.json")).unwrap();
    r.build("").0.unwrap();
    let (out, said) = r.build("");
    out.unwrap();
    let first = r.find("first.dat");
    assert_eq!(first.len(), 2);
    for dir in first.iter().map(|f| f.parent().unwrap()) {
        let live = dir == r.root().join("game");
        assert!(live || said.contains(&*dir.to_string_lossy()), "{said}");
    }
    assert!(!said.contains("by hand"), "{said}");
    assert!(!said.contains("(saves kept)"), "{said}");
}

#[test]
fn an_installer_rebuild_names_the_depot_builds_files() {
    let r = Rebuilds::new(true);
    std::fs::create_dir_all(r.root().join("game")).unwrap();
    std::fs::write(r.root().join("game/save.dat"), "mine").unwrap();
    r.build("").0.unwrap();
    let (out, said) = r.build("");
    out.unwrap();
    assert!(r.root().join("game/save.dat").is_file());
    let game = r.root().join("game").display().to_string();
    assert!(said.contains(&format!("are still in {game}")), "{said}");
    assert!(said.contains("in its old prefix"), "{said}");
}

#[test]
fn an_app_with_its_prefix_inside_is_never_deleted() {
    let mut r = Rebuilds::new(false);
    // From before an app said whose it is.
    r.any = true;
    let save = r.app().join("Contents/Resources/prefix/drive_c/save.dat");
    std::fs::create_dir_all(save.parent().unwrap()).unwrap();
    std::fs::write(&save, "mine").unwrap();
    for step in ["copying", "old-app-aside", "app-in-place"] {
        assert!(r.build(&format!("fail:{step}")).0.is_err());
        assert!(save.is_file(), "{step}");
    }
    r.build("kill:old-app-aside").0.unwrap_err();
    let (out, said) = r.build("");
    out.unwrap();
    let kept = std::fs::read_dir(&r.opts.out_dir)
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .find(|p| p.to_string_lossy().contains(".old-"))
        .expect("the old app under another name");
    assert!(
        kept.join("Contents/Resources/prefix/drive_c/save.dat")
            .is_file()
    );
    assert!(said.contains(&*kept.to_string_lossy()), "{said}");
    r.assert_settled();
    // A portable build replaces only the app, and planning one replaces nothing.
    r.opts.portable = true;
    let before = tree_digest(&r.app());
    macapp::plan(&r.opts, None, &mut |_| {}).unwrap();
    assert!(r.build("fail:old-app-aside").0.is_err());
    assert_eq!(tree_digest(&r.app()), before);
    r.build("").0.unwrap();
    r.assert_settled();
}

#[test]
fn a_rebuild_that_cant_go_well_is_refused_before_it_starts() {
    let mut r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let game = r.root().join("game");
    std::fs::write(game.join("save.dat"), "mine").unwrap();
    let before = (tree_digest(&r.root()), tree_digest(&r.app()));
    let refused = |r: &Rebuilds, why: &str| {
        let (out, said) = r.build("");
        let e = out.unwrap_err();
        assert!(e.contains(why), "{e}");
        assert!(!said.contains("the rebuild failed"), "{said}");
        r.assert_settled();
    };
    // The source is the game's own folder, by its path or through the prefix's link.
    let tree = r.opts.game_tree.clone();
    for own in [
        game.clone(),
        r.root().join("prefix/drive_c/GOG/Treasure Adventure Game"),
    ] {
        r.opts.game_tree = Some(own);
        refused(&r, "this game's own folder");
    }
    r.opts.game_tree = tree;
    // Two copies of the app, and the recorded one gone.
    let state = std::fs::read_to_string(r.root().join("state.toml")).unwrap();
    let folders = ["one", "two"].map(|f| r.tmp.path().join(f));
    for f in &folders {
        let to = f.join("Treasure Adventure Game.app");
        std::fs::create_dir_all(f).unwrap();
        macapp::bundle::clone_tree(&r.app(), &to).unwrap();
    }
    // SAFETY: env mutation under ENV_LOCK, held by `r`.
    unsafe {
        std::env::set_var(
            "GOGO_TEST_APPLICATIONS",
            std::env::join_paths(&folders).unwrap(),
        );
    }
    let gone = state.replace(&*r.opts.out_dir.to_string_lossy(), "/nonexistent");
    std::fs::write(r.root().join("state.toml"), gone).unwrap();
    refused(&r, "is in two places");
    unsafe { std::env::remove_var("GOGO_TEST_APPLICATIONS") };
    std::fs::write(r.root().join("state.toml"), state).unwrap();
    register_as_launcher(&r.root().join(".launchers"));
    refused(&r, "is running");
    std::fs::remove_dir_all(r.root().join(".launchers")).unwrap();
    assert!(before == (tree_digest(&r.root()), tree_digest(&r.app())));
    // `game/` is a link.
    let real = r.tmp.path().join("elsewhere");
    std::fs::rename(&game, &real).unwrap();
    std::os::unix::fs::symlink(&real, &game).unwrap();
    refused(&r, "is a link");
    assert!(real.join("save.dat").is_file());
}

#[test]
fn a_failed_rebuild_of_a_game_that_was_started_puts_nothing_back() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    std::fs::write(r.root().join("game/save.dat"), "mine").unwrap();
    let l4 = r.l4();
    std::fs::create_dir_all(l4.parent().unwrap()).unwrap();
    // Started once the apps are being switched.
    let launchers = r.root().join(".launchers");
    let (out, dir) = (r.opts.out_dir.clone(), launchers.clone());
    let starter = std::thread::spawn(move || {
        while !out.join(".Treasure Adventure Game.gogo-old.app").exists() {
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        register_as_launcher(&dir);
    });
    let (out, said) = r.build("fail:override");
    starter.join().unwrap();
    out.unwrap_err();
    assert!(
        said.contains("nothing was put back, because the game is in use"),
        "{said}"
    );
    // The old app is still under its hidden name.
    let old = r
        .opts
        .out_dir
        .canonicalize()
        .unwrap()
        .join(".Treasure Adventure Game.gogo-old.app");
    assert!(old.is_dir());
    assert!(
        said.contains(&format!("The old app is {}", old.display())),
        "{said}"
    );
    assert!(r.root().join("game/save.dat").is_file());
    std::fs::remove_dir_all(&launchers).unwrap();
    r.build("").0.unwrap();
    assert!(r.root().join("game/save.dat").is_file());
    r.assert_settled();
}

#[test]
fn a_rebuild_beside_a_killed_one_keeps_an_edited_override() {
    // An installer names its game late: with no app at the output path yet, the
    // killed build is found only while this one is making its own app.
    let mut r = Rebuilds::new(true);
    r.build("").0.unwrap();
    r.opts.out_dir = r.tmp.path().join("other");
    r.build("kill:switched").0.unwrap_err();
    r.build("").0.unwrap();
    r.assert_settled();
    // Edited after the kill: the player's edit stays.
    std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
    std::fs::write(r.l4(), on_this_os("renderer = \"dxmt\"\n")).unwrap();
    r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
    r.build("kill:override-written").0.unwrap_err();
    let edited = on_this_os("renderer = \"wined3d\"\nenv = { A = \"1\" }\n");
    std::fs::write(r.l4(), &edited).unwrap();
    r.opts.renderer = macapp::RendererChoice::Auto;
    r.build("").0.unwrap();
    assert_eq!(std::fs::read_to_string(r.l4()).unwrap(), edited);
}

#[test]
fn a_game_started_while_its_files_are_copied_is_not_switched() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    std::fs::write(r.root().join("game/save.dat"), "mine").unwrap();
    // The overlay is merged between the copy and the switch, and says so.
    let overlay = r.cache().join("gog-support/1/1/app");
    std::fs::create_dir_all(&overlay).unwrap();
    std::fs::write(overlay.join("extra.dat"), "x").unwrap();
    let launchers = r.root().join(".launchers");
    let plan = macapp::plan(&r.opts, None, &mut |_| {}).unwrap();
    let e = macapp::execute(&plan, CodesignPolicy::Skip, &mut |ev| {
        if let ProgressEvent::Warn { message } = ev
            && message.starts_with("merged GOG support overlay")
        {
            register_as_launcher(&launchers);
        }
    })
    .unwrap_err();
    assert!(e.to_string().contains("is running"), "{e}");
    assert!(r.root().join("game/save.dat").is_file());
    assert!(macapp::rebuild::kept(&r.root()).is_empty());
    r.assert_settled();
}

#[test]
fn an_override_edited_after_a_kill_stays() {
    let mut r = Rebuilds::new(false);
    r.build("").0.unwrap();
    std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
    let mine = on_this_os("renderer = \"dxmt\"\n");
    let edited = on_this_os("renderer = \"dxmt\"\nenv = { A = \"1\" }\n");
    // Edited after a kill before the build wrote it.
    for step in [
        "copying",
        "old-aside",
        "switched",
        "app",
        "override-announced",
    ] {
        std::fs::write(r.l4(), &mine).unwrap();
        r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
        r.build(&format!("kill:{step}")).0.unwrap_err();
        assert_eq!(std::fs::read_to_string(r.l4()).unwrap(), mine, "{step}");
        std::fs::write(r.l4(), &edited).unwrap();
        r.opts.renderer = macapp::RendererChoice::Auto;
        r.build("").0.unwrap();
        assert_eq!(std::fs::read_to_string(r.l4()).unwrap(), edited, "{step}");
    }
    // None before, and one made after the kill.
    std::fs::remove_file(r.l4()).unwrap();
    r.build("kill:override-written").0.unwrap_err();
    std::fs::write(r.l4(), &mine).unwrap();
    r.build("").0.unwrap();
    assert_eq!(std::fs::read_to_string(r.l4()).unwrap(), mine);
}

fn a_full_disk_changes_nothing(installer: bool) {
    let mut r = Rebuilds::new(installer);
    r.build("").0.unwrap();
    let [game, prefix] = r.folders();
    for dir in [&game, &prefix] {
        std::fs::write(dir.join("save.dat"), "mine").unwrap();
    }
    std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
    std::fs::write(r.l4(), on_this_os("renderer = \"dxmt\"\n")).unwrap();
    r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
    let look = || {
        (
            tree_digest(&r.app()),
            tree_digest(&game),
            std::fs::read(prefix.join("save.dat")).unwrap(),
            std::fs::read(r.l4()).unwrap(),
        )
    };
    let before = look();
    let stages = ["copying", "switching", "switched", "app", "override"];
    for stage in stages {
        let (out, said) = r.build(&format!("full:{stage}"));
        assert!(out.is_err(), "{stage}");
        assert!(look() == before, "{stage}: {said}");
        assert!(
            said.contains("the old app and game files are back in place"),
            "{stage}: {said}"
        );
        assert!(!said.contains("not everything"), "{stage}: {said}");
        // It got as far as the stage: what was in place by then is set aside.
        let switched = matches!(stage, "switched" | "app" | "override");
        let named = match installer {
            true => said.contains(".failed-20"),
            false => said.contains("deleted the failed rebuild's game files"),
        };
        assert_eq!(
            switched || installer && stage == "switching",
            named,
            "{stage}: {said}"
        );
        for p in macapp::rebuild::kept(&r.root()) {
            std::fs::remove_dir_all(p).unwrap();
        }
        r.assert_settled();
    }
    // The next build starts from the old ones.
    r.opts.renderer = macapp::RendererChoice::Auto;
    let (out, said) = r.build("");
    out.unwrap();
    assert!(!said.contains("was stopped"), "{said}");
    let saves = r.find("save.dat");
    assert_eq!(saves.len(), 2, "{saves:?}");
    let live = |p: &std::path::PathBuf| *p == game.join("save.dat");
    assert!(installer || saves.iter().any(live), "{saves:?}");
}

#[test]
fn a_full_disk_changes_nothing_in_a_depot_rebuild() {
    a_full_disk_changes_nothing(false);
}

#[test]
fn a_full_disk_changes_nothing_in_an_installer_rebuild() {
    a_full_disk_changes_nothing(true);
}

#[test]
fn a_journal_that_isnt_gogos_changes_nothing() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    std::fs::write(r.root().join("game/save.dat"), "mine").unwrap();
    r.build("kill:switched").0.unwrap_err();
    let raw = std::fs::read_to_string(r.journal()).unwrap();
    let good: serde_json::Value = serde_json::from_str(&raw).unwrap();
    let before = (tree_digest(&r.root()), tree_digest(&r.app()));
    let with = |key: &str, value: serde_json::Value| {
        let mut j = good.clone();
        j[key] = value;
        j.to_string()
    };
    for (bad, why) in [
        (with("schema", 2.into()), "schema 2"),
        (with("old", "../../compat".into()), "unexpected name"),
        (with("folder", "/etc".into()), "unexpected name"),
        (with("app", "/tmp/../x.app".into()), "unexpected path"),
        // What it says isn't sent to the terminal as it is.
        (with("stage", "\u{1b}[2J".into()), "\\u{1b}[2J"),
        ("{".into(), "EOF"),
    ] {
        std::fs::write(r.journal(), bad).unwrap();
        let e = r.build("").0.unwrap_err();
        assert!(e.contains(why) && e.contains("nothing was changed"), "{e}");
        assert!(!e.contains('\u{1b}'));
        assert!(before == (tree_digest(&r.root()), tree_digest(&r.app())));
    }
    // One in the game's folder is nobody's.
    std::fs::write(r.root().join("rebuild-journal.json"), "{").unwrap();
    std::fs::write(r.journal(), raw).unwrap();
    r.build("").0.unwrap();
    r.assert_settled();
}

#[test]
fn a_failed_first_build_claims_nothing_and_leaves_no_copies() {
    let r = Rebuilds::new(false);
    for _ in 0..3 {
        for step in ["copying", "switched", "app"] {
            let (out, said) = r.build(&format!("fail:{step}"));
            out.unwrap_err();
            assert!(!said.contains("back in place"), "{step}: {said}");
            assert_eq!(macapp::rebuild::kept(&r.root()).len(), 0, "{step}");
            assert!(!r.root().join("game").exists());
        }
    }
    r.build("").0.unwrap();
}

#[test]
fn a_failure_after_a_stopped_rebuild_says_whose_files_are_back() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    std::fs::write(r.root().join("game/save.dat"), "mine").unwrap();
    for (kill, back) in [
        (
            "switched",
            "the old app and the stopped rebuild's game files are back in place",
        ),
        (
            "app-in-place",
            "the stopped rebuild's app and game files are back in place",
        ),
    ] {
        r.build(&format!("kill:{kill}")).0.unwrap_err();
        let (out, said) = r.build("fail:switched");
        out.unwrap_err();
        assert!(said.contains(back), "{kill}: {said}");
        let game = r.root().join("game");
        assert!(game.join("save.dat").is_file());
        for save in r.find("save.dat") {
            let dir = save.parent().unwrap();
            assert!(
                dir == game || said.contains(&*dir.to_string_lossy()),
                "{said}"
            );
        }
    }
}

#[test]
fn an_app_that_comes_back_is_not_replaced_without_yes() {
    let mut r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let app = tree_digest(&r.app());
    r.build("kill:old-app-aside").0.unwrap_err();
    assert!(!r.app().exists());
    r.opts.overwrite = false;
    let e = r.build("").0.unwrap_err();
    assert!(e.contains("already exists"), "{e}");
    // Nothing moved: setup still brings it back.
    assert_eq!(tree_digest(&r.hidden("old")), app);
    assert!(r.journal().is_file() && !r.app().exists());
    r.set_up("").unwrap();
    assert_eq!(tree_digest(&r.app()), app);
    r.assert_settled();
}

#[test]
fn an_app_whose_own_prefix_is_in_use_is_left_alone() {
    let mut r = Rebuilds::new(false);
    // From before an app said whose it is.
    r.any = true;
    let drive = r.app().join("Contents/Resources/prefix/drive_c");
    std::fs::create_dir_all(&drive).unwrap();
    let stub = r.tmp.path().join("wine-stub");
    std::fs::copy(std::env::current_exe().unwrap(), &stub).unwrap();
    let mut child = std::process::Command::new(&stub)
        .args(["--exact", "stub_wine_process", "--ignored"])
        .env("GOGO_STUB_WINE", "1")
        .current_dir(&drive)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let prefix = r.app().join("Contents/Resources/prefix");
    let seen = wait_until(10, || !macapp::doctor::prefix_procs(&prefix).is_empty());
    let (out, _) = r.build("");
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(seen);
    let e = out.unwrap_err();
    assert!(e.contains("still running from"), "{e}");
    assert!(drive.is_dir());
    r.build("").0.unwrap();
}

#[test]
fn a_stopped_rebuild_leaves_the_disk_unmapped() {
    let r = Rebuilds::new(false);
    // The support installer needs `z:`, so it is mapped from there on.
    let support = r.cache().join("gog-support/galaxy_support.exe");
    std::fs::create_dir_all(support.parent().unwrap()).unwrap();
    std::fs::write(support, "MZ").unwrap();
    r.build("").0.unwrap();
    let z = r.root().join("prefix/dosdevices/z:");
    assert!(!z.is_symlink());
    for step in ["copying", "switched"] {
        r.build(&format!("kill:{step}")).0.unwrap_err();
        assert!(!z.is_symlink(), "{step}");
    }
    // One stopped later has it, until the next build looks at it.
    std::os::unix::fs::symlink("/", &z).unwrap();
    assert_eq!(r.build("kill:started").0.unwrap_err(), "killed");
    assert!(!z.is_symlink());
    r.build("").0.unwrap();
    std::os::unix::fs::symlink("/", &z).unwrap();
    r.build("fail:app").0.unwrap_err();
    assert!(!z.is_symlink());
}

#[test]
fn what_lies_in_the_games_folder_cant_hold_a_rebuild_up() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let pipe = |at: std::path::PathBuf| {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        let _ = std::fs::remove_file(&at);
        let made = std::process::Command::new("mkfifo").arg(&at).status();
        assert!(made.unwrap().success());
    };
    // Not a launcher's record.
    let me = std::process::id().to_string();
    pipe(r.root().join(".launchers").join(me));
    r.build("").0.unwrap();
    pipe(r.root().join("launch.conf"));
    let e = r.build("").0.unwrap_err();
    assert!(e.contains("launch.conf: not a regular file"), "{e}");
    pipe(r.root().join("state.toml"));
    let e = r.build("").0.unwrap_err();
    assert!(e.contains("state.toml: not a regular file"), "{e}");
}

#[test]
fn a_linked_folder_in_the_prefix_is_refused() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let gog = r.root().join("prefix/drive_c/GOG");
    let away = r.tmp.path().join("away");
    std::fs::create_dir_all(away.join("Treasure Adventure Game")).unwrap();
    std::fs::write(away.join("Treasure Adventure Game/save.dat"), "mine").unwrap();
    std::fs::remove_dir_all(&gog).unwrap();
    std::os::unix::fs::symlink(&away, &gog).unwrap();
    let e = r.build("").0.unwrap_err();
    assert!(e.contains("is a link"), "{e}");
    assert!(away.join("Treasure Adventure Game/save.dat").is_file());
}

#[test]
fn a_failed_portable_installer_names_no_deleted_folder() {
    let mut r = Rebuilds::new(true);
    let setup = r.tmp.path().join("setup_fail_inno.exe");
    std::fs::write(&setup, b"MZ").unwrap();
    r.opts.installer = Some(setup);
    r.opts.portable = true;
    let e = r.build("").0.unwrap_err();
    assert!(e.starts_with("installer exited 1\nlast lines"), "{e}");
    assert!(!e.contains("kept at") && !e.contains(".build-"), "{e}");
}

#[test]
fn a_removed_games_stopped_rebuild_is_forgotten() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    r.build("kill:switched").0.unwrap_err();
    assert!(r.journal().is_file());
    let game = macapp::apps::get(r.id, &r.tmp.path().join("logs"))
        .unwrap()
        .unwrap();
    macapp::apps::remove(&game, false).unwrap();
    let (out, said) = r.build("");
    out.unwrap();
    assert!(!said.contains("was stopped"), "{said}");
}

#[test]
fn a_stopped_rebuild_is_settled_whatever_the_output_path_looks_like() {
    let mut r = Rebuilds::new(false);
    let real = r.opts.out_dir.clone();
    std::fs::create_dir_all(&real).unwrap();
    std::fs::create_dir_all(r.tmp.path().join("other")).unwrap();
    let link = r.tmp.path().join("link");
    std::os::unix::fs::symlink(&real, &link).unwrap();
    // From this process's folder up to `/` and down again.
    let mut relative = std::path::PathBuf::new();
    for _ in std::env::current_dir().unwrap().components().skip(1) {
        relative.push("..");
    }
    let from_root = real.canonicalize().unwrap();
    relative.push(from_root.strip_prefix("/").unwrap());
    assert!(relative.is_relative() && relative.is_dir());
    let mut saves = 0;
    for out in [relative, r.tmp.path().join("other/../out"), link] {
        r.opts.out_dir = out.clone();
        let app = real.join("Treasure Adventure Game.app");
        r.build("").0.unwrap();
        for step in ["copying", "old-aside", "switched", "old-app-aside"] {
            let save = r.root().join(format!("game/{saves}.dat"));
            std::fs::write(save, "mine").unwrap();
            r.build(&format!("kill:{step}")).0.unwrap_err();
            // The next one names the folder another way.
            r.opts.out_dir = real.clone();
            let (built, said) = r.build("");
            built.unwrap_or_else(|e| panic!("{} {step}: {e}", out.display()));
            assert!(said.contains("was stopped"), "{said}");
            assert!(app.is_dir());
            r.assert_settled();
            for n in 0..=saves {
                assert!(r.root().join(format!("game/{n}.dat")).is_file(), "{step}");
            }
            r.opts.out_dir = out.clone();
            saves += 1;
        }
    }
}

#[test]
fn a_linked_folder_doesnt_stop_an_installer_rebuilds_undo() {
    let mut r = Rebuilds::new(true);
    r.build("").0.unwrap();
    let gog = r.root().join("prefix/drive_c/GOG");
    let away = r.tmp.path().join("away");
    std::fs::rename(&gog, &away).unwrap();
    std::os::unix::fs::symlink(&away, &gog).unwrap();
    std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
    std::fs::write(r.l4(), on_this_os("renderer = \"dxmt\"\n")).unwrap();
    let files = [
        r.l4(),
        r.root().join("state.toml"),
        r.root().join("launch.conf"),
    ];
    let look = || files.each_ref().map(|f| std::fs::read(f).unwrap());
    let before = look();
    r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
    for step in ["switched", "override-written"] {
        let (out, said) = r.build(&format!("fail:{step}"));
        out.unwrap_err();
        assert!(!said.contains("not everything"), "{said}");
        assert!(look() == before, "{step}");
        assert!(gog.is_symlink());
        r.assert_settled();
    }
    // Stopped in the middle of the switch.
    r.build("kill:old-aside").0.unwrap_err();
    r.build("").0.unwrap();
    r.assert_settled();
}

#[test]
fn a_folder_linked_during_the_copy_is_not_switched() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let overlay = r.cache().join("gog-support/1/1/app");
    std::fs::create_dir_all(&overlay).unwrap();
    std::fs::write(overlay.join("extra.dat"), "x").unwrap();
    let away = r.tmp.path().join("away");
    let save = away.join("GOG/Treasure Adventure Game/save.dat");
    std::fs::create_dir_all(save.parent().unwrap()).unwrap();
    std::fs::write(&save, "mine").unwrap();
    let drive = r.root().join("prefix/drive_c");
    let plan = macapp::plan(&r.opts, None, &mut |_| {}).unwrap();
    let e = macapp::execute(&plan, CodesignPolicy::Skip, &mut |ev| {
        if let ProgressEvent::Warn { message } = ev
            && message.starts_with("merged GOG support overlay")
        {
            std::fs::rename(&drive, drive.with_file_name("was")).unwrap();
            std::os::unix::fs::symlink(&away, &drive).unwrap();
        }
    })
    .unwrap_err();
    assert!(e.to_string().contains("drive_c is a link"), "{e}");
    assert!(save.is_file());
    r.assert_settled();
}

#[test]
fn a_linked_dosdevices_is_left_alone() {
    let r = Rebuilds::new(false);
    let support = r.cache().join("gog-support/galaxy_support.exe");
    std::fs::create_dir_all(support.parent().unwrap()).unwrap();
    std::fs::write(support, "MZ").unwrap();
    r.build("").0.unwrap();
    let devices = r.root().join("prefix/dosdevices");
    let away = r.tmp.path().join("away");
    std::fs::rename(&devices, &away).unwrap();
    std::os::unix::fs::symlink(&away, &devices).unwrap();
    std::os::unix::fs::symlink("/somewhere", away.join("mine")).unwrap();
    let before = tree_digest(&away);
    for at in ["fail:app", "kill:app", ""] {
        let _ = r.build(at);
        assert!(tree_digest(&away) == before, "{at}");
    }
    // Nor is a `z:` in there gogo's to remove.
    std::os::unix::fs::symlink("/", away.join("z:")).unwrap();
    r.build("fail:app").0.unwrap_err();
    assert!(away.join("z:").is_symlink());
}

/// Where the next build goes when it is told no folder.
fn replace_in_place(r: &mut Rebuilds) {
    let here = r.tmp.path().join("here");
    std::fs::create_dir_all(&here).unwrap();
    let place = macapp::place::place(Some(r.id), None, None, &here).unwrap();
    assert_eq!(place.note, None);
    (r.opts.out_dir, r.opts.name) = (place.folder, place.name);
}

#[test]
fn a_rebuild_without_a_folder_replaces_the_renamed_app_where_it_is() {
    for installer in [false, true] {
        let mut r = Rebuilds::new(installer);
        r.build("").0.unwrap();
        // Renamed, and gogo was told.
        let app = r.opts.out_dir.join("Mine.app");
        std::fs::rename(r.app(), &app).unwrap();
        macapp::setup::setup(r.id, Some(&app)).unwrap();
        std::fs::write(app.join("old"), "").unwrap();
        for kill in ["kill:old-app-aside", "kill:app-in-place", ""] {
            replace_in_place(&mut r);
            assert_eq!(r.opts.name.as_deref(), Some("Mine"), "{kill}");
            let (out, said) = r.build(kill);
            assert_eq!(out.is_ok(), kill.is_empty(), "{said}");
            assert!(!said.contains("left alone"), "{said}");
        }
        r.assert_settled();
        assert!(!app.join("old").exists());
        let apps = std::fs::read_dir(&r.opts.out_dir).unwrap().count();
        assert_eq!(apps, 1);
    }
}

#[test]
fn a_killed_rebuild_of_a_moved_app_goes_on_where_it_was() {
    let mut r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let apps = r.tmp.path().join("apps");
    std::fs::create_dir_all(&apps).unwrap();
    std::fs::rename(r.app(), apps.join(r.app().file_name().unwrap())).unwrap();
    // SAFETY: env mutation under ENV_LOCK, held by `r`.
    unsafe { std::env::set_var("GOGO_TEST_APPLICATIONS", &apps) };
    for kill in ["kill:old-app-aside", ""] {
        replace_in_place(&mut r);
        assert_eq!(
            r.opts.out_dir.canonicalize().unwrap(),
            apps.canonicalize().unwrap(),
            "{kill}"
        );
        assert_eq!(r.build(kill).0.is_ok(), kill.is_empty());
    }
    unsafe { std::env::remove_var("GOGO_TEST_APPLICATIONS") };
    r.assert_settled();
    assert!(r.app().is_dir());
}

#[test]
fn an_app_built_elsewhere_leaves_the_first_alone_and_says_so() {
    for installer in [false, true] {
        let mut r = Rebuilds::new(installer);
        r.build("").0.unwrap();
        let first = r.app();
        let before = tree_digest(&first);
        r.opts.out_dir = r.tmp.path().join("other");
        let (out, said) = r.build("");
        out.unwrap();
        assert!(tree_digest(&first) == before);
        let line = format!("{} is left alone", first.display());
        assert_eq!(said.matches(&line).count(), 1, "{said}");
        // The second is the game's app now.
        let (_, said) = r.build("");
        assert!(!said.contains("left alone"), "{said}");
    }
}

/// What an app or its game chose can't end a finding's line or reach the terminal (#1231).
#[cfg(target_os = "macos")]
#[test]
fn doctor_shows_titles_and_paths_escaped() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let (_, app, _) = app_check_game(t);
    let odd = app.with_file_name("A\nok   \u{1b}[2J.app");
    std::fs::rename(&app, &odd).unwrap();
    let state = macapp::launch::GameDirs::for_game("1000000001")
        .unwrap()
        .state_toml;
    let mut table: toml::Table = std::fs::read_to_string(&state).unwrap().parse().unwrap();
    table.insert("bundle".into(), odd.to_str().unwrap().into());
    std::fs::write(&state, table.to_string()).unwrap();
    let toml = odd.join("Contents/Resources/gogo-launch.toml");
    let good = std::fs::read_to_string(&toml).unwrap();
    let bundle = || {
        let opts = macapp::doctor::DoctorOptions {
            host: doctor_host(t, false),
            stop_leftovers: false,
        };
        let r = macapp::doctor::doctor("1000000001", &opts).unwrap();
        for f in &r.findings {
            let texts = f.hint.iter().chain(&f.detail).chain([&f.message]);
            for text in texts.flat_map(|text| text.split('\n')) {
                assert_eq!(gogo::fmt::visible(text), text);
            }
        }
        r.findings
            .into_iter()
            .find(|f| f.check == "bundle")
            .unwrap()
    };
    let folder = app.parent().unwrap().display().to_string();
    let path = format!("{folder}/A\\u{{a}}ok   \\u{{1b}}[2J.app");

    let title = good.lines().find(|l| l.starts_with("title = ")).unwrap();
    let text = good.replace(title, r#"title = "B\nfail \u001b[31m""#);
    std::fs::write(&toml, text).unwrap();
    let want = format!("{path} (B\\u{{a}}fail \\u{{1b}}[31m)");
    assert_eq!(bundle().message, want);

    // An error keeps its own lines, the quoted file's too.
    std::fs::write(&toml, "schema = 1\nx = \u{202e}\u{1b}[31m\n").unwrap();
    let said = bundle().message;
    let start = format!("compat file {path}/Contents/Resources/gogo-launch.toml: ");
    assert!(said.starts_with(&start), "{said}");
    assert!(said.lines().count() > 1, "{said}");
    assert!(said.contains("x = \\u{202e}\\u{1b}[31m"), "{said}");
    // Given its path, the command itself fails.
    let host = doctor_host(t, false);
    let opts = macapp::doctor::DoctorOptions {
        host,
        stop_leftovers: false,
    };
    let e = macapp::doctor::doctor(odd.to_str().unwrap(), &opts).unwrap_err();
    assert_eq!(e.to_string(), said);
    std::fs::remove_file(&toml).unwrap();
    assert!(bundle().message.starts_with("cannot read "));
    app_check_done(guard);
}

/// #1224: the hint has the app's folder and name; the desktop app's has neither.
#[test]
fn doctors_rebuild_hints_name_the_apps_folder() {
    let guard = ENV_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let tmp = tempfile::tempdir().unwrap();
    let t = tmp.path();
    let (_, app, _) = app_check_game(t);
    let host = doctor_host(t, false);
    let hint = |check: &str| {
        let opts = macapp::doctor::DoctorOptions {
            host: doctor_host(t, false),
            stop_leftovers: false,
        };
        let limit = std::time::Duration::from_secs(60);
        let limits = macapp::doctor::Limits {
            codesign: limit,
            wine: limit,
        };
        [
            macapp::doctor::doctor("1000000001", &opts).unwrap(),
            macapp::doctor::check("1000000001", &host, limits).unwrap(),
        ]
        .map(|r| {
            let f = r.findings.into_iter().find(|f| f.check == check);
            f.unwrap().hint.unwrap()
        })
    };
    let out = t.join("out").canonicalize().unwrap();
    let to = format!("--out='{}' --name='Rebel'", out.display());
    let whole = format!("rebuild the bundle: gogo mac-app 1000000001 {to} --yes");
    let plain = "rebuild the bundle: gogo mac-app 1000000001 --yes";
    assert_eq!(hint("codesign"), [&*whole, plain]);

    let toml = app.join("Contents/Resources/gogo-launch.toml");
    let good = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, "no").unwrap();
    let ask = "`gogo mac-app doctor 1000000001` in a terminal says how to rebuild it";
    let shown = out.join("Rebel.app").display().to_string();
    let unknown = format!(
        "rebuild the bundle: gogo mac-app 1000000001 {to}. gogo can't tell what {shown} is: this \
         would replace it"
    );
    assert_eq!(hint("bundle"), [&*unknown, ask]);
    std::fs::remove_file(&toml).unwrap();
    assert_eq!(hint("bundle"), [&*unknown, ask]);

    // What the desktop app sends people here for, the command finds too.
    std::fs::write(&toml, good.replace("1000000001", "7")).unwrap();
    let other =
        format!("rebuild the bundle: gogo mac-app 1000000001. {shown} is another game's app");
    assert_eq!(hint("bundle"), [&*other, ask]);
    std::fs::write(t.join("elsewhere.toml"), &good).unwrap();
    std::fs::remove_file(&toml).unwrap();
    std::os::unix::fs::symlink(t.join("elsewhere.toml"), &toml).unwrap();
    assert_eq!(hint("bundle"), [&*unknown, ask]);
    std::fs::remove_file(&toml).unwrap();
    std::fs::write(&toml, &good).unwrap();
    let mode = |m| {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&app, std::fs::Permissions::from_mode(m)).unwrap();
    };
    mode(0o777);
    assert_eq!(hint("bundle"), [&*whole, ask]);
    mode(0o755);
    std::fs::rename(&app, t.join("real.app")).unwrap();
    std::os::unix::fs::symlink(t.join("real.app"), &app).unwrap();
    let link = "put the app itself there, not a link to it";
    assert_eq!(hint("bundle"), [link, ask]);
    std::fs::remove_file(&app).unwrap();
    std::fs::rename(t.join("real.app"), &app).unwrap();

    let portable = "[portable]\nwine = \"no\"\ngame = \"game/Rebel\"\n";
    std::fs::write(&toml, format!("{good}\n{portable}")).unwrap();
    let rebuild = format!("rebuild the bundle: gogo mac-app 1000000001 --portable {to} --yes");
    assert_eq!(hint("codesign"), [&*rebuild, ask]);
    assert_eq!(hint("renderer"), [&*rebuild, ask]);
    app_check_done(guard);
}

#[test]
fn an_app_that_is_not_the_games_is_not_replaced() {
    let toml = |app: &std::path::Path| app.join("Contents/Resources/gogo-launch.toml");
    for installer in [false, true] {
        for built in [false, true] {
            let mut r = Rebuilds::new(installer);
            let app = r.app();
            r.build("").0.unwrap();
            let good = std::fs::read_to_string(toml(&app)).unwrap();
            let away = r.tmp.path().join("away.app");
            if !built {
                std::fs::remove_dir_all(r.root()).unwrap();
            }
            for what in [
                "another game's",
                "no config",
                "unreadable",
                "a link",
                "a file",
            ] {
                match what {
                    "another game's" => {
                        let text = good.replace(&format!("\"{}\"", r.id), "\"777\"");
                        assert_ne!(text, good);
                        std::fs::write(toml(&app), text).unwrap();
                    }
                    "no config" => std::fs::remove_file(toml(&app)).unwrap(),
                    "unreadable" => std::fs::write(toml(&app), "no").unwrap(),
                    "a link" => {
                        std::fs::write(toml(&app), &good).unwrap();
                        std::fs::rename(&app, &away).unwrap();
                        std::os::unix::fs::symlink(&away, &app).unwrap();
                    }
                    _ => {
                        std::fs::remove_file(&app).unwrap();
                        std::fs::write(&app, "mine").unwrap();
                    }
                }
                let before = tree_digest(r.tmp.path().join("out").as_path());
                let state = std::fs::read(r.root().join("state.toml")).ok();
                let (out, said) = r.build("");
                let e = out.unwrap_err();
                assert!(e.contains("so it isn't replaced"), "{what}: {e} {said}");
                assert!(e.contains("give both `--out` and `--name`"), "{e}");
                let now = tree_digest(r.tmp.path().join("out").as_path());
                assert!(now == before, "{what}");
                assert_eq!(std::fs::read(r.root().join("state.toml")).ok(), state);
                let games = r.root().parent().unwrap().to_path_buf();
                let left = std::fs::read_dir(games).unwrap().flatten();
                let left: Vec<_> = left.map(|e| e.file_name()).collect();
                assert!(
                    !left
                        .iter()
                        .any(|n| n.to_string_lossy().starts_with(".build-")),
                    "{what}: {left:?}"
                );
            }
            // Told to.
            r.any = true;
            r.build("").0.unwrap();
            assert!(app.join("Contents/Info.plist").is_file());
        }
    }
}

#[test]
fn a_refused_build_does_not_call_another_games_files_its_own() {
    let mut r = Rebuilds::new(true);
    r.build("").0.unwrap();
    // The app and an old version of game 777, with a save.
    let toml = r.app().join("Contents/Resources/gogo-launch.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(&toml, text.replace("gogid = \"1\"", "gogid = \"777\"")).unwrap();
    let old = r.root().with_file_name("777").join("game.old-1");
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("save.dat"), "theirs").unwrap();
    let (out, said) = r.build("");
    assert!(out.unwrap_err().contains("so it isn't replaced"));
    assert!(
        !said.contains("game.old-1") && !said.contains("Delete"),
        "{said}"
    );
    // The build that is told to names its own.
    r.any = true;
    let (out, said) = r.build("fail:app");
    out.unwrap_err();
    assert!(!said.contains("game.old-1"), "{said}");
    assert!(old.join("save.dat").is_file());
}

/// An app put there while a build ran, by someone else.
#[test]
fn an_app_swapped_during_a_build_is_not_replaced() {
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    let toml = r.app().join("Contents/Resources/gogo-launch.toml");
    let plan = macapp::plan(&r.opts, None, &mut |_| {}).unwrap();
    let e = macapp::execute(&plan, CodesignPolicy::Skip, &mut |ev| {
        if matches!(ev, ProgressEvent::PrefixStaged) {
            std::fs::write(&toml, "no").unwrap();
        }
    })
    .unwrap_err();
    assert!(e.to_string().contains("so it isn't replaced"), "{e}");
    assert_eq!(std::fs::read(&toml).unwrap(), b"no");
    r.assert_settled();
}

#[test]
fn a_killed_rebuild_replaces_no_other_app_when_it_goes_on() {
    let conf = "Contents/Resources/gogo-launch.toml";
    // The app became something else meanwhile: refused before the stopped one is settled.
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    r.build("kill:switched").0.unwrap_err();
    std::fs::write(r.app().join(conf), "no").unwrap();
    let (out, said) = r.build("");
    assert!(out.unwrap_err().contains("so it isn't replaced"));
    assert!(!said.contains("starting again"), "{said}");
    assert!(r.journal().is_file());
    drop(r);

    // It would come back from its hidden name: refused before anything moves.
    let r = Rebuilds::new(false);
    r.build("").0.unwrap();
    r.build("kill:old-app-aside").0.unwrap_err();
    let hidden = r
        .app()
        .with_file_name(".Treasure Adventure Game.gogo-old.app");
    std::fs::write(hidden.join(conf), "no").unwrap();
    let (out, said) = r.build("");
    assert!(out.unwrap_err().contains("so it isn't replaced"));
    assert!(!said.contains("starting again"), "{said}");
    assert_eq!(std::fs::read(hidden.join(conf)).unwrap(), b"no");
    assert!(r.journal().is_file() && !r.app().exists());
}

// — the player's files in a rebuild (#1220) —

impl Rebuilds {
    fn game(&self, rel: &str) -> std::path::PathBuf {
        self.root().join("game").join(rel)
    }

    fn depot(&self, rel: &str) -> std::path::PathBuf {
        self.opts.game_tree.as_ref().unwrap().join(rel)
    }

    fn read(&self, rel: &str) -> String {
        std::fs::read_to_string(self.game(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    fn asides(&self) -> std::path::PathBuf {
        self.tmp.path().join("home/saves-aside").join(self.id)
    }

    /// What is put aside, without the time, and its text.
    fn aside(&self) -> Vec<(String, String)> {
        let Ok(times) = std::fs::read_dir(self.asides()) else {
            return Vec::new();
        };
        let mut out: Vec<_> = times
            .flatten()
            .flat_map(|t| tree_digest(&t.path()))
            .filter(|(rel, _)| !rel.ends_with('/'))
            .map(|(rel, raw)| (rel, String::from_utf8(raw).unwrap()))
            .collect();
        out.sort();
        out
    }

    /// GOG's support installer is there, and does `script` in the game's folder.
    fn support(&self, script: &str) {
        let dir = self.cache().join("gog-support/1/1");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("galaxy_1.exe"), "MZ").unwrap();
        // SAFETY: env mutation under ENV_LOCK, held by `self`.
        unsafe { std::env::set_var("FAKE_SUPPORT", script) };
    }

    fn ok(&self) -> String {
        let (out, said) = self.build("");
        out.unwrap_or_else(|e| panic!("{e}\n{said}"));
        self.assert_settled();
        said
    }
}

fn pairs(list: &[(&str, &str)]) -> Vec<(String, String)> {
    let own = |(a, b): &(&str, &str)| (a.to_string(), b.to_string());
    list.iter().map(own).collect()
}

#[test]
fn a_rebuild_brings_saves_and_settings_along() {
    let r = Rebuilds::new(false);
    for (name, text) in [
        ("both.ini", "v1"),
        ("mine.ini", "v1"),
        ("dlc.pak", "v1"),
        ("dlc.ini", "v1"),
    ] {
        std::fs::write(r.depot(name), text).unwrap();
    }
    r.ok();
    std::fs::create_dir(r.game("saves")).unwrap();
    for (name, text) in [
        ("saves/one.sav", "slot 1"),
        ("both.ini", "my both"),
        ("mine.ini", "my mine"),
        ("dlc.ini", "my dlc"),
    ] {
        std::fs::write(r.game(name), text).unwrap();
    }
    // The next build has another `both.ini`, and no DLC.
    std::fs::write(r.depot("both.ini"), "version 2").unwrap();
    std::fs::remove_file(r.depot("dlc.pak")).unwrap();
    std::fs::remove_file(r.depot("dlc.ini")).unwrap();
    for n in 1..=3 {
        let said = r.ok();
        assert_eq!(r.read("saves/one.sav"), "slot 1", "{n}");
        assert_eq!(r.read("mine.ini"), "my mine", "{n}");
        assert_eq!(r.read("dlc.ini"), "my dlc", "{n}");
        assert_eq!(r.read("both.ini"), "version 2", "{n}");
        assert!(!r.game("dlc.pak").exists(), "{n}");
        assert_eq!(r.aside(), pairs(&[("game/both.ini", "my both")]), "{n}");
        assert!(
            said.contains("kept 3 files the game or you added or changed"),
            "{said}"
        );
        assert_eq!(said.contains("put 1 file aside in"), n == 1, "{said}");
        assert!(
            said.contains("deleted the old game's folder: everything in it"),
            "{said}"
        );
        assert!(macapp::rebuild::kept(&r.root()).is_empty(), "{n}");
        assert!(!said.contains("by hand"), "{said}");
    }
}

#[test]
fn a_support_installer_takes_no_settings_away() {
    let r = Rebuilds::new(false);
    r.support("echo default > set.ini; echo first > once.ini; echo a > new.ini");
    r.ok();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    std::fs::write(r.game("save.dat"), "mine").unwrap();
    // This one makes no `once.ini`.
    r.support("echo default > set.ini; rm save.dat; echo b > new.ini");
    for n in 1..=2 {
        let said = r.ok();
        assert!(said.contains("put the other versions aside in"), "{said}");
        assert_eq!(r.read("set.ini"), "mine", "{n}");
        assert_eq!(r.read("save.dat"), "mine", "{n}");
        assert_eq!(r.read("once.ini"), "first\n", "{n}");
        assert_eq!(r.read("new.ini"), "b\n", "{n}");
    }
    let over = ("overwritten/set.ini", "default\n");
    assert_eq!(r.aside(), pairs(&[over, over]));
    // Its own files stay its own: a newer one wins, and nothing is put aside for it.
    r.support("echo second > once.ini");
    r.ok();
    assert_eq!(r.read("once.ini"), "second\n");
    assert_eq!(r.aside().len(), 2);
}

#[test]
fn a_kill_beside_the_support_installer_loses_neither_version() {
    let r = Rebuilds::new(false);
    r.support("echo default > set.ini; echo first > once.ini");
    r.ok();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    std::fs::write(r.game("gone.sav"), "mine").unwrap();
    r.support("echo default > set.ini; rm gone.sav");
    r.build("kill:support").0.unwrap_err();
    // Before anything else: finished, and what may be newer in the game stays.
    r.build("kill:started").0.unwrap_err();
    assert_eq!(r.read("gone.sav"), "mine");
    assert_eq!(r.read("once.ini"), "first\n");
    assert_eq!(r.read("set.ini"), "default\n");
    assert_eq!(r.aside(), pairs(&[("game/set.ini", "mine")]));
}

#[test]
fn without_a_record_only_what_is_surely_the_players_goes_in() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    std::fs::remove_file(r.game(".gogo-files.json")).unwrap();
    std::fs::write(r.game("save.dat"), "mine").unwrap();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    std::fs::write(r.depot("data/level1.dat"), "version 2").unwrap();
    let said = r.ok();
    assert_eq!(r.read("save.dat"), "mine");
    assert_eq!(r.read("set.ini"), "v1");
    assert_eq!(r.read("data/level1.dat"), "version 2");
    let aside = pairs(&[("game/set.ini", "mine"), ("unsure/data/level1.dat", "x")]);
    assert_eq!(r.aside(), aside);
    assert!(
        said.contains("gogo can't tell whether they are yours"),
        "{said}"
    );

    // And when the app is newer than the save, nobody knows.
    std::fs::remove_dir_all(r.asides()).unwrap();
    std::fs::remove_file(r.game(".gogo-files.json")).unwrap();
    let toml = r.app().join("Contents/Resources/gogo-launch.toml");
    let later = std::time::SystemTime::now() + std::time::Duration::from_secs(60);
    let file = std::fs::File::options().append(true).open(toml).unwrap();
    file.set_modified(later).unwrap();
    r.ok();
    assert!(!r.game("save.dat").exists());
    assert_eq!(r.aside(), pairs(&[("unsure/save.dat", "mine")]));
}

#[test]
fn a_forged_record_drops_nothing() {
    use std::os::unix::fs::MetadataExt as _;
    let r = Rebuilds::new(false);
    r.ok();
    std::fs::write(r.game("save.dat"), "mine").unwrap();
    let m = std::fs::metadata(r.game("save.dat")).unwrap();
    let path = r.game(".gogo-files.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
    // The game says that its save came with it.
    record["laid"]["save.dat"] = serde_json::json!({
        "size": m.len(),
        "mtime": [m.mtime(), m.mtime_nsec()],
        "ctime": [m.ctime(), m.ctime_nsec()],
        "source": null,
    });
    std::fs::write(&path, record.to_string()).unwrap();
    r.ok();
    assert_eq!(r.read("save.dat"), "mine");
    // Nor does one that is a link, a folder or no record at all.
    for n in 0..3 {
        std::fs::write(r.game("save.dat"), "mine").unwrap();
        std::fs::remove_file(&path).unwrap();
        match n {
            0 => std::os::unix::fs::symlink(r.tmp.path().join("elsewhere"), &path).unwrap(),
            1 => std::fs::create_dir(&path).unwrap(),
            _ => std::fs::write(&path, "{").unwrap(),
        }
        r.ok();
        assert_eq!(r.read("save.dat"), "mine", "{n}");
        assert!(path.symlink_metadata().unwrap().is_file(), "{n}");
        assert!(r.aside().is_empty(), "{n}: {:?}", r.aside());
    }
    assert!(!r.tmp.path().join("elsewhere").exists());
}

#[test]
fn what_cant_be_brought_along_stops_the_rebuild() {
    use std::os::unix::fs::PermissionsExt as _;
    let r = Rebuilds::new(false);
    for name in ["a.ini", "b.ini"] {
        std::fs::write(r.depot(name), "v1").unwrap();
    }
    r.ok();
    for name in ["a.ini", "b.ini"] {
        std::fs::write(r.game(name), "mine").unwrap();
        std::fs::write(r.depot(name), "version 2").unwrap();
    }
    std::fs::create_dir(r.game("saves")).unwrap();
    std::fs::write(r.game("saves/one.sav"), "mine").unwrap();
    let mode = |rel: &str, mode| {
        std::fs::set_permissions(r.game(rel), std::fs::Permissions::from_mode(mode)).unwrap();
    };
    let failed = |why: &str| {
        let (out, said) = r.build("");
        out.unwrap_err();
        assert!(
            said.contains("the old app and game files are back in place"),
            "{said}"
        );
        r.assert_settled();
        assert!(macapp::rebuild::kept(&r.root()).is_empty(), "{why}");
    };
    // A folder nobody can look into: there could be a save in it.
    mode("saves", 0o000);
    failed("folder");
    mode("saves", 0o755);
    // The second of two files: the first is put aside by then, as on a disk that gets full.
    mode("b.ini", 0o000);
    failed("file");
    assert!(r.aside().is_empty(), "{:?}", r.aside());
    mode("b.ini", 0o644);
    // Nothing can be put aside at all.
    std::fs::remove_dir_all(r.tmp.path().join("home/saves-aside")).ok();
    std::fs::write(r.tmp.path().join("home/saves-aside"), "").unwrap();
    failed("aside");
    for name in ["a.ini", "b.ini", "saves/one.sav"] {
        assert_eq!(r.read(name), "mine");
    }
}

#[test]
fn what_gogo_writes_itself_does_not_come_back() {
    let r = Rebuilds::new(false);
    r.ok();
    std::fs::create_dir_all(r.game("Apps/Shaders")).unwrap();
    std::fs::create_dir_all(r.game("Shaders")).unwrap();
    for (name, text) in [
        ("Apps/ddraw.dll", "MZ-older"),
        ("Apps/ddraw.ini", "; gogo: an older one"),
        ("Apps/Shaders/a.fx", "older"),
        ("goggame-1207659013.info", "{}"),
        // The game's own shaders: no cnc-ddraw is beside them.
        ("Shaders/b.fx", "mine"),
    ] {
        std::fs::write(r.game(name), text).unwrap();
    }
    r.ok();
    assert!(!r.game("Apps").exists());
    assert_ne!(r.read("goggame-1207659013.info"), "{}");
    assert_eq!(r.read("Shaders/b.fx"), "mine");
    let aside: Vec<String> = r.aside().into_iter().map(|(rel, _)| rel).collect();
    let apps = ["Shaders/a.fx", "ddraw.dll", "ddraw.ini"].map(|n| format!("game/Apps/{n}"));
    assert_eq!(aside[..3], apps);
    assert_eq!(aside[3..], ["game/goggame-1207659013.info"]);
}

#[test]
fn a_rebuild_killed_before_the_switch_puts_nothing_aside_twice() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    for step in ["carried", "old-aside"] {
        r.build(&format!("kill:{step}")).0.unwrap_err();
        assert_eq!(r.aside(), pairs(&[("game/set.ini", "mine")]), "{step}");
    }
    // Beyond it, the game goes on without that file: the next build says where it is.
    r.build("kill:switched").0.unwrap_err();
    let said = r.ok();
    let named = format!("put files aside in {}", r.asides().display());
    assert!(said.contains(&named), "{said}");
    assert_eq!(r.aside(), pairs(&[("game/set.ini", "mine")]));
}

#[test]
fn nothing_is_put_back_under_a_game_that_runs() {
    let r = Rebuilds::new(false);
    r.support("echo default > set.ini");
    r.ok();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    // Started while the support installer ran.
    let (ready, launchers) = (r.tmp.path().join("ready"), r.root().join(".launchers"));
    register_as_launcher(&ready);
    let cp = format!("cp -R '{}' '{}'", ready.display(), launchers.display());
    r.support(&format!("echo default > set.ini; {cp}"));
    let (out, said) = r.build("");
    out.unwrap_err();
    assert!(said.contains("the game is in use"), "{said}");
    assert!(!said.contains("Files were put aside"), "{said}");
    assert_eq!(r.read("set.ini"), "default\n");
    std::fs::remove_dir_all(&launchers).unwrap();
    r.support("");
    r.ok();
    assert_eq!(r.aside(), pairs(&[("game/set.ini", "mine")]));
}

#[test]
fn a_game_in_use_after_the_switch_hears_where_its_files_are() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.support("");
    r.ok();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    std::fs::write(r.game("save.dat"), "mine").unwrap();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    let (ready, launchers) = (r.tmp.path().join("ready"), r.root().join(".launchers"));
    register_as_launcher(&ready);
    r.support(&format!(
        "cp -R '{}' '{}'",
        ready.display(),
        launchers.display()
    ));
    let (out, said) = r.build("");
    out.unwrap_err();
    std::fs::remove_dir_all(&launchers).unwrap();
    let named = format!("Files were put aside in {}", r.asides().display());
    assert!(said.contains(&named), "{said}");
}

#[test]
fn no_file_of_the_player_chooses_the_program() {
    let r = Rebuilds::new(false);
    r.ok();
    let info = r#"{"name":"X","rootGameId":"1207659013","playTasks":[{"type":"FileTask","category":"game","path":"Evil.exe","isPrimary":true}]}"#;
    let away = r.tmp.path().join("away");
    for dir in [&away, &r.game("AAA"), &r.game("deep/er")] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("Evil.exe"), "MZ").unwrap();
        std::fs::write(dir.join("goggame-1.info"), info).unwrap();
    }
    std::os::unix::fs::symlink(&away, r.game("AAB")).unwrap();
    r.ok();
    let toml = r.app().join("Contents/Resources/gogo-launch.toml");
    let toml = std::fs::read_to_string(toml).unwrap();
    assert!(!toml.contains("Evil"), "{toml}");
    assert_eq!(r.read("AAA/Evil.exe"), "MZ");
    assert_eq!(r.read("deep/er/goggame-1.info"), info);
    let aside: Vec<String> = r.aside().into_iter().map(|(rel, _)| rel).collect();
    assert_eq!(aside, ["game/AAA/goggame-1.info", "game/AAB"]);
}

#[test]
fn a_support_installer_never_writes_through_the_players_links() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    let away = r.tmp.path().join("away");
    std::fs::create_dir(&away).unwrap();
    for name in ["one.sav", "set.ini"] {
        std::fs::write(away.join(name), "mine").unwrap();
    }
    let link = |to: &std::path::Path, rel: &str| {
        std::fs::remove_file(r.game(rel)).ok();
        std::os::unix::fs::symlink(to, r.game(rel)).unwrap();
    };
    link(&away, "Saves");
    link(&away.join("set.ini"), "set.ini");
    let writes = "mkdir -p Saves; echo default > Saves/one.sav; echo default > set.ini";
    let intact = |what: &str| {
        for name in ["one.sav", "set.ini"] {
            let text = std::fs::read_to_string(away.join(name)).unwrap();
            assert_eq!(text, "mine", "{what}: {name}");
        }
    };
    r.support(writes);
    let said = r.ok();
    intact("rebuilt");
    assert!(r.game("Saves").is_symlink() && r.game("set.ini").is_symlink());
    let over =
        ["Saves/one.sav", "set.ini"].map(|n| (format!("overwritten/{n}"), "default\n".into()));
    assert_eq!(r.aside(), over);
    assert!(
        said.contains("brought back 2 files that had changed"),
        "{said}"
    );

    // Killed beside it: what is in the game by then may be newer, so the links go aside.
    std::fs::remove_dir_all(r.asides()).unwrap();
    r.build("kill:support").0.unwrap_err();
    r.build("kill:started").0.unwrap_err();
    intact("killed");
    assert!(!r.game("Saves").is_symlink());
    let links: Vec<String> = r.aside().into_iter().map(|(rel, _)| rel).collect();
    assert_eq!(links, ["game/Saves", "game/set.ini"]);

    // Killed before it: nothing is in their way.
    drop(r);
    let r = Rebuilds::new(false);
    r.ok();
    std::os::unix::fs::symlink("/nowhere", r.game("Saves")).unwrap();
    r.build("kill:switched").0.unwrap_err();
    assert!(!r.game("Saves").is_symlink());
    r.build("kill:started").0.unwrap_err();
    assert!(r.game("Saves").is_symlink());
}

#[test]
fn what_an_installer_made_of_a_shipped_file_stays_or_is_named() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("conf.ini"), "v1").unwrap();
    r.support("echo configured > conf.ini");
    r.ok();
    // The next runs leave it alone.
    r.support("");
    for n in 1..=2 {
        r.ok();
        assert_eq!(r.read("conf.ini"), "configured\n", "{n}");
    }
    assert!(r.aside().is_empty());
    std::fs::write(r.depot("conf.ini"), "version 2").unwrap();
    let said = r.ok();
    assert_eq!(r.read("conf.ini"), "version 2");
    assert_eq!(r.aside(), pairs(&[("game/conf.ini", "configured\n")]));
    assert!(
        said.contains("the game has something else in their place"),
        "{said}"
    );
    // One that writes it has the last word over its own earlier one.
    r.support("echo again > conf.ini");
    r.ok();
    r.support("echo newest > conf.ini");
    r.ok();
    assert_eq!(r.read("conf.ini"), "newest\n");
    assert_eq!(r.aside().len(), 1);
}

#[test]
fn an_installers_file_from_a_killed_rebuild_doesnt_stay_for_ever() {
    let r = Rebuilds::new(false);
    r.ok();
    r.support("echo a > opt.ini; echo a > once.ini");
    r.build("kill:support").0.unwrap_err();
    // It can be the player's by now, so it isn't dropped either.
    r.support("echo b > opt.ini");
    for n in 1..=2 {
        r.ok();
        assert_eq!(r.read("opt.ini"), "b\n", "{n}");
        assert_eq!(r.read("once.ini"), "a\n", "{n}");
        assert_eq!(r.aside(), pairs(&[("game/opt.ini", "a\n")]), "{n}");
    }
}

#[test]
fn gogos_working_names_in_the_game_are_no_obstacle() {
    let r = Rebuilds::new(false);
    r.ok();
    for dir in [".gogo-tmp-1", ".gogo-files.json.tmp", "saves/.gogo-tmp-1"] {
        std::fs::create_dir_all(r.game(dir)).unwrap();
        std::fs::write(r.game(dir).join("one.sav"), "mine").unwrap();
    }
    for _ in 0..2 {
        r.ok();
        for dir in [".gogo-tmp-1", ".gogo-files.json.tmp", "saves/.gogo-tmp-1"] {
            assert_eq!(r.read(&format!("{dir}/one.sav")), "mine");
        }
    }
}

#[test]
fn a_file_locked_in_finder_stops_no_rebuild() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    let chflags = |args: &[&str], at: &std::path::Path| {
        let done = std::process::Command::new("/usr/bin/chflags")
            .args(args)
            .arg(at)
            .status();
        assert!(done.unwrap().success());
    };
    for name in ["set.ini", "save.dat"] {
        std::fs::write(r.game(name), "mine").unwrap();
        chflags(&["uchg"], &r.game(name));
    }
    let stops = [
        "fail:carried",
        "kill:carried",
        "kill:put-back",
        "kill:started",
        "",
    ];
    let results = stops.map(|at| (at, r.build(at).0));
    let live = r.read("save.dat");
    // Or the temporary folder can't be removed.
    chflags(&["-R", "nouchg"], r.tmp.path());
    for (at, out) in results {
        let why = out.err().unwrap_or_default();
        let expected = match at.split_once(':') {
            Some(("fail", step)) => format!("stopped at {step}"),
            Some(_) => "killed".to_string(),
            None => String::new(),
        };
        assert_eq!(why, expected, "{at}");
    }
    assert_eq!(live, "mine");
    r.assert_settled();
}

#[test]
fn a_copied_folder_without_a_record_tells_nothing() {
    let r = Rebuilds::new(false);
    r.ok();
    std::fs::remove_file(r.game(".gogo-files.json")).unwrap();
    std::fs::write(r.game("mod.pak"), "from another build").unwrap();
    // Copied: every change time is new, and later than the app.
    let copy = r.root().join("copy");
    let cp = std::process::Command::new("/bin/cp")
        .arg("-Rp")
        .arg(r.game(""))
        .arg(&copy)
        .status();
    assert!(cp.unwrap().success());
    std::fs::remove_dir_all(r.game("")).unwrap();
    std::fs::rename(&copy, r.root().join("game")).unwrap();
    r.ok();
    assert!(!r.game("mod.pak").exists());
    assert_eq!(
        r.aside(),
        pairs(&[("unsure/mod.pak", "from another build")])
    );
}

#[test]
fn files_from_before_an_installers_build_are_said_to_be() {
    let r = Rebuilds::new(false);
    r.ok();
    std::fs::write(r.game("save.dat"), "mine").unwrap();
    // The app was made from an installer since, which leaves `game/` as it was.
    let path = r.app().join("Contents/Resources/gogo-launch.toml");
    let toml = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("lane = \"installer\"\n{toml}")).unwrap();
    let said = r.ok();
    assert_eq!(r.read("save.dat"), "mine");
    assert!(
        said.contains("was from the last build from the depot"),
        "{said}"
    );
    assert!(!r.ok().contains("was from the last build from the depot"));
}

#[test]
fn a_linked_shaders_folder_isnt_written_through() {
    let r = Rebuilds::new(false);
    r.ok();
    let away = r.tmp.path().join("away");
    std::fs::create_dir(&away).unwrap();
    std::os::unix::fs::symlink(&away, r.game("Shaders")).unwrap();
    std::fs::create_dir(r.game("Apps")).unwrap();
    std::fs::create_dir(r.game("Apps/shaders")).unwrap();
    std::os::unix::fs::symlink(&away, r.game("Apps/shaders/in")).unwrap();
    r.ok();
    let aside: Vec<String> = r.aside().into_iter().map(|(rel, _)| rel).collect();
    assert_eq!(aside, ["game/Apps/shaders/in", "game/Shaders"]);
    assert!(!r.game("Shaders").exists() && !r.game("Shaders").is_symlink());
}

#[test]
fn what_a_kill_leaves_unclear_never_costs_the_players_own() {
    let writes = "echo default > mine.ini";
    let rig = |stop: &str| {
        let r = Rebuilds::new(false);
        r.ok();
        std::fs::write(r.game("mine.ini"), "mine").unwrap();
        r.support(writes);
        r.build(stop).0.unwrap_err();
        r
    };
    // Changed again after the kill.
    let r = rig("kill:support");
    std::fs::write(r.game("mine.ini"), "newest").unwrap();
    r.ok();
    assert_eq!(r.read("mine.ini"), "newest");

    // An undo put the old game back, and was stopped before it was done.
    drop(r);
    let r = rig("kill:support");
    let kept = macapp::rebuild::kept(&r.root());
    assert_eq!(kept.len(), 1, "{kept:?}");
    std::fs::rename(r.game(""), r.root().join("game.failed-20260102T030405")).unwrap();
    std::fs::rename(&kept[0], r.root().join("game")).unwrap();
    std::fs::write(r.game("late.ini"), "mine").unwrap();
    r.support("echo default > mine.ini; echo default > late.ini");
    r.ok();
    assert_eq!(r.read("mine.ini"), "mine");
    assert_eq!(r.read("late.ini"), "mine");
}

#[test]
fn a_kill_at_the_very_end_has_named_what_was_put_aside() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    std::fs::write(r.game("set.ini"), "mine").unwrap();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    let (out, said) = r.build("kill:closing");
    assert_eq!(out.unwrap_err(), "killed");
    assert!(said.contains(&*r.asides().to_string_lossy()), "{said}");
    r.ok();
    r.assert_settled();
}

/// A folder the game was played in, and what the player has there.
fn played(r: &Rebuilds) -> std::path::PathBuf {
    let dir = r.tmp.path().join("played");
    macapp::bundle::clone_tree(r.opts.game_tree.as_ref().unwrap(), &dir).unwrap();
    for (name, text) in [
        ("slot1.sav", "one"),
        ("slot2.sav", "two"),
        ("set.ini", "mine"),
    ] {
        std::fs::write(dir.join(name), text).unwrap();
    }
    dir
}

#[test]
fn saves_in_the_folder_a_game_was_built_from_are_not_taken_for_the_games() {
    let mut r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    let depot = r.opts.game_tree.replace(played(&r));
    r.ok();
    std::fs::write(r.game("slot1.sav"), "played on").unwrap();
    r.opts.game_tree = depot;
    let said = r.ok();
    assert_eq!(r.read("slot1.sav"), "played on");
    assert_eq!(r.read("set.ini"), "v1");
    let aside = pairs(&[("unsure/set.ini", "mine"), ("unsure/slot2.sav", "two")]);
    assert_eq!(r.aside(), aside);
    assert!(said.contains("put 2 files aside in"), "{said}");
    assert!(
        said.contains("gogo can't tell whether they are yours"),
        "{said}"
    );
    // Built from the depot now: as quiet as ever, also for a file that goes.
    std::fs::remove_file(r.depot("set.ini")).unwrap();
    std::fs::write(r.depot("Game.exe"), "MZ, version 2").unwrap();
    let said = r.ok();
    assert!(!r.game("set.ini").exists());
    assert!(!said.contains("aside in"), "{said}");
    assert_eq!(r.aside(), aside);
}

#[test]
fn a_record_that_doesnt_say_what_gog_shipped_proves_nothing() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("dlc.pak"), "v1").unwrap();
    r.ok();
    // As the first gogo that wrote one did.
    let path = r.game(".gogo-files.json");
    let old = std::fs::read_to_string(&path).unwrap();
    let old = old.replace(",\"shipped\":true", "");
    let old = old.replace(",\"shipped\":false", "");
    assert!(!old.contains("shipped"));
    std::fs::write(&path, &old).unwrap();
    use sha2::Digest as _;
    let seals = r.journal().with_file_name(format!("{}.records", r.id));
    std::fs::write(seals, format!("{:x}", sha2::Sha256::digest(&old))).unwrap();
    std::fs::write(r.game("one.sav"), "mine").unwrap();
    std::fs::remove_file(r.depot("dlc.pak")).unwrap();
    r.ok();
    assert_eq!(r.read("one.sav"), "mine");
    assert_eq!(r.aside(), pairs(&[("unsure/dlc.pak", "v1")]));
}

#[test]
fn what_is_in_the_depot_cache_but_wasnt_downloaded_is_not_the_games() {
    let mut r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    // Played right there, or a whole folder put there by hand.
    r.downloads = false;
    std::fs::write(r.depot("slot.sav"), "mine").unwrap();
    let record = r.cache().join(gogo::gog::depot::RECORD);
    std::fs::write(r.depot("set.ini"), "changed").unwrap();
    r.ok();
    std::fs::remove_file(r.depot("slot.sav")).unwrap();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    r.ok();
    let mut aside = pairs(&[("unsure/set.ini", "changed"), ("unsure/slot.sav", "mine")]);
    assert_eq!(r.aside(), aside);

    // A stopped switch to another build leaves the files of both.
    for stopped in [true, false] {
        std::fs::write(r.depot("dlc.pak"), "v1").unwrap();
        r.downloaded();
        let text = std::fs::read_to_string(&record).unwrap();
        let text = text.replacen('{', r#"{"upgrading":{"from":"1","to":"2"},"#, 1);
        match stopped {
            true => std::fs::write(&record, text).unwrap(),
            false => std::fs::remove_file(&record).unwrap(),
        }
        r.ok();
        std::fs::remove_file(r.depot("dlc.pak")).unwrap();
        r.ok();
        aside.push(("unsure/dlc.pak".into(), "v1".into()));
        aside.sort();
        assert_eq!(r.aside(), aside, "{stopped}");
    }
}

#[test]
fn a_save_in_a_cache_that_a_download_completed_is_not_the_games() {
    let mut r = Rebuilds::new(false);
    r.downloads = false;
    let clean = r.tmp.path().join("clean");
    std::fs::write(r.depot("dlc.pak"), "v1").unwrap();
    macapp::bundle::clone_tree(&r.cache(), &clean).unwrap();
    // A folder the game was played in, put there by hand, with a file missing.
    std::fs::write(r.depot("slot1.sav"), "one").unwrap();
    std::fs::remove_file(r.depot("dlc.pak")).unwrap();
    r.download(|| std::fs::write(r.depot("dlc.pak"), "v1").unwrap());
    // Played there, and another download.
    std::fs::write(r.depot("slot2.sav"), "two").unwrap();
    r.download(|| ());
    r.ok();
    // The cache is cleared, and the next version downloaded.
    std::fs::remove_dir_all(r.cache()).unwrap();
    std::fs::write(clean.join("Treasure Adventure Game/dlc.pak"), "version 2").unwrap();
    r.download(|| macapp::bundle::clone_tree(&clean, &r.cache()).unwrap());
    let said = r.ok();
    let saves = [("unsure/slot1.sav", "one"), ("unsure/slot2.sav", "two")];
    assert_eq!(r.aside(), pairs(&saves));
    assert!(said.contains("put 2 files aside in"), "{said}");
}

// — `mac-app setup` after a killed rebuild (#1252) —

/// The steps of going back, each a place to be killed at.
const BACK: [&str; 6] = [
    "back-new-app",
    "back-aside",
    "back-folder",
    "back-files",
    "back-app",
    "back-closed",
];

impl Rebuilds {
    /// `gogo mac-app setup`, stopped `at`: what it said, or why it failed.
    fn set_up(&self, at: &str) -> Result<String, String> {
        self.set_up_for(at, None)
    }

    /// [`Self::set_up`] as the app `bundle` asks for it.
    fn set_up_for(&self, at: &str, bundle: Option<&std::path::Path>) -> Result<String, String> {
        // SAFETY: env mutation under ENV_LOCK, held by `self`.
        unsafe { std::env::set_var("GOGO_TEST_REBUILD", at) };
        let out = std::panic::catch_unwind(|| macapp::setup::setup(self.id, bundle));
        unsafe { std::env::remove_var("GOGO_TEST_REBUILD") };
        match out {
            Ok(r) => r.map(|o| o.warnings.join("\n")).map_err(|e| e.to_string()),
            Err(_) => Err("killed".into()),
        }
    }

    /// A game that was built and played, marked so that old and new can be told apart.
    fn played(installer: bool) -> Rebuilds {
        let mut r = Rebuilds::new(installer);
        r.with_flags();
        r.opts.renderer = macapp::RendererChoice::Auto;
        r.build("").0.unwrap();
        r.with_flags();
        r.play("mine");
        std::fs::write(r.app().join("Contents/Resources/old"), "").unwrap();
        r
    }

    /// From here on, builds have a flag to write to the override file.
    fn with_flags(&mut self) {
        std::fs::create_dir_all(self.l4().parent().unwrap()).unwrap();
        std::fs::write(self.l4(), on_this_os("renderer = \"dxmt\"\n")).unwrap();
        self.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
    }

    /// Save in the game's folder and in the prefix.
    fn play(&self, text: &str) {
        for dir in self.folders() {
            std::fs::write(dir.join("save.dat"), text).unwrap();
        }
    }

    /// The old app is in place, and a new one isn't.
    fn is_old(&self) -> bool {
        self.app().join("Contents/Resources/old").exists()
    }

    fn assert_saves(&self, step: &str) {
        for dir in self.folders() {
            let save = std::fs::read_to_string(dir.join("save.dat"));
            assert_eq!(save.unwrap(), "mine", "{step}: {}", dir.display());
        }
    }
}

/// Whether the app a build stopped at `step` made is in place.
fn is_placed_at(step: &str) -> bool {
    matches!(
        step,
        "app-in-place" | "override" | "override-announced" | "override-written"
    )
}

fn setup_settles_a_killed_rebuild(installer: bool) {
    for step in STEPS.into_iter().filter(|s| passes(s, installer)) {
        let r = Rebuilds::played(installer);
        assert_eq!(r.build(&format!("kill:{step}")).0.unwrap_err(), "killed");
        let before = r.root().join("state.toml");
        let before = std::fs::read(before).unwrap();
        // The source is gone: neither way needs it.
        std::fs::remove_dir_all(r.cache()).unwrap();
        let said = r.set_up("").unwrap_or_else(|e| panic!("{step}: {e}"));
        r.assert_settled();
        assert_eq!(r.is_old(), !is_placed_at(step), "{step}: {said}");
        if is_placed_at(step) && installer {
            assert!(said.contains("in its old prefix"), "{step}: {said}");
            assert_eq!(r.find("save.dat").len(), 2, "{step}");
        } else {
            r.assert_saves(step);
        }
        let untouched = ["copying", "recorded", "carried"].contains(&step) && !installer
            || (installer && step == "copying");
        assert_eq!(
            said.contains("was undone"),
            !untouched && !is_placed_at(step),
            "{step}: {said}"
        );
        if r.is_old() {
            assert_eq!(std::fs::read(r.root().join("state.toml")).unwrap(), before);
        }
        // What was made and may have been played is kept and named.
        for p in macapp::rebuild::kept(&r.root()) {
            let p = p.display().to_string();
            assert!(said.contains(&p), "{step}: {p} in {said}");
        }
        let said = r.set_up("").unwrap();
        assert!(!said.contains("rebuild"), "{step}: a second run: {said}");
    }
}

#[test]
fn setup_settles_a_killed_depot_rebuild() {
    setup_settles_a_killed_rebuild(false);
}

#[test]
fn setup_settles_a_killed_installer_rebuild() {
    setup_settles_a_killed_rebuild(true);
}

/// Setup itself is killed on the way back; then it runs again, or a build comes first.
fn going_back_can_be_killed(installer: bool, backs: &[&str]) {
    for (step, fails) in [("switched", false), ("app-in-place", true)] {
        for back in backs.iter().filter(|b| fails || **b != "back-new-app") {
            for build in [false, true] {
                let at = format!("{step}, {back}, {build}");
                let r = Rebuilds::played(installer);
                r.build(&format!("kill:{step}")).0.unwrap_err();
                let wine = r.tmp.path().join("runtime");
                let away = r.tmp.path().join("runtime-away");
                if fails {
                    // Setup can't finish it without its Wine.
                    std::fs::rename(&wine, &away).unwrap();
                }
                let killed = r.set_up(&format!("kill:{back}"));
                assert_eq!(killed.unwrap_err(), "killed", "{at}");
                // The half-made app goes after it: without that one, the old app would
                // read as the new one in place.
                assert_eq!(r.journal().exists(), *back != "back-closed", "{at}");
                // It goes on back, also when finishing would work by now.
                if fails {
                    std::fs::rename(&away, &wine).unwrap();
                }
                if build {
                    let (out, said) = r.build("");
                    out.unwrap_or_else(|e| panic!("{at}: {e}\n{said}"));
                    // An installer build starts with a new prefix, and names the old one.
                    if installer {
                        assert_eq!(r.find("save.dat").len(), 2, "{at}: {said}");
                    } else {
                        r.assert_saves(&at);
                    }
                    assert!(!r.is_old(), "{at}");
                } else {
                    let said = r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
                    assert!(r.is_old(), "{at}: {said}");
                    r.assert_saves(&at);
                    if *back == "back-closed" {
                        // Only the half-made app is left, for the next build to delete.
                        r.build("").0.unwrap();
                    }
                }
                r.assert_settled();
            }
        }
    }
}

#[test]
fn going_back_from_a_depot_rebuild_can_be_killed() {
    going_back_can_be_killed(false, &BACK);
}

#[test]
fn going_back_from_an_installer_rebuild_can_be_killed() {
    // The files' part differs, and is the same function for both.
    going_back_can_be_killed(true, &BACK[..2]);
}

#[test]
fn a_rebuild_that_cant_be_finished_is_undone() {
    let r = Rebuilds::played(false);
    r.build("kill:override").0.unwrap_err();
    std::fs::rename(r.tmp.path().join("runtime"), r.tmp.path().join("away")).unwrap();
    let said = r.set_up("").unwrap();
    assert!(said.contains("couldn't be finished"), "{said}");
    assert!(said.contains("was undone") && r.is_old(), "{said}");
    r.assert_saves("undone");
    r.assert_settled();
    // No app of the failed build is left that could be started on the old files.
    let apps = std::fs::read_dir(&r.opts.out_dir).unwrap().count();
    assert_eq!(apps, 1);
}

/// There was a game, which only the journal says: its app was elsewhere, its files gone.
#[test]
fn a_rebuild_is_undone_where_the_game_had_no_files() {
    let mut r = Rebuilds::played(false);
    std::fs::remove_dir_all(r.root().join("game")).unwrap();
    let old = r.app();
    r.opts.out_dir = r.tmp.path().join("other");
    r.any = true;
    r.build("kill:app-in-place").0.unwrap_err();
    std::fs::rename(r.tmp.path().join("runtime"), r.tmp.path().join("away")).unwrap();
    let said = r.set_up("").unwrap();
    assert!(said.contains("was undone"), "{said}");
    assert!(old.exists() && !r.app().exists());
    assert!(!r.root().join("game").exists());
    let kept = macapp::rebuild::kept(&r.root());
    assert!(
        kept.iter().any(|p| p.join("Game.exe").is_file()),
        "{kept:?}"
    );
    r.assert_settled();
}

/// Killed while it finished a rebuild: the old app stays until setup is done.
#[test]
fn finishing_a_rebuild_can_be_killed() {
    for at in ["finished", "finish-closed"] {
        let r = Rebuilds::played(false);
        r.build("kill:app-in-place").0.unwrap_err();
        assert_eq!(r.set_up(&format!("kill:{at}")).unwrap_err(), "killed");
        r.set_up("").unwrap();
        assert!(!r.is_old(), "{at}");
        r.assert_saves(at);
        r.build("").0.unwrap();
        r.assert_saves(at);
        r.assert_settled();
    }
}

/// The flags of a build that stopped before it wrote them are written; going back takes
/// them out again.
#[test]
fn the_override_file_follows_the_way_a_stopped_rebuild_goes() {
    let mine = on_this_os("renderer = \"dxmt\"\n");
    for (step, broken) in [
        ("override-announced", false),
        ("override-written", false),
        ("override-written", true),
    ] {
        let r = Rebuilds::played(false);
        r.build(&format!("kill:{step}")).0.unwrap_err();
        if broken {
            std::fs::rename(r.tmp.path().join("runtime"), r.tmp.path().join("away")).unwrap();
        }
        r.set_up("").unwrap();
        let now = std::fs::read_to_string(r.l4()).unwrap();
        assert_eq!(now.contains("wined3d"), !broken, "{step}: {now}");
        assert_eq!(now == mine, broken);
        r.assert_settled();
    }
}

/// A first build has nothing to go back to: once its app is in place, setup finishes it,
/// and before that there is none.
#[test]
fn setup_after_a_first_build_that_was_killed() {
    for installer in [false, true] {
        // Nothing is brought along into it.
        let steps = STEPS.into_iter().filter(|s| *s != "carried");
        for step in steps.filter(|s| passes(s, installer)) {
            let mut r = Rebuilds::new(installer);
            r.with_flags();
            let killed = r.build(&format!("kill:{step}")).0;
            assert_eq!(killed, Err("killed".into()), "{step}, {installer}");
            let out = r.set_up("");
            assert_eq!(out.is_ok(), is_placed_at(step), "{step}: {out:?}");
            if let Err(e) = out {
                assert!(e.contains("build the game again"), "{step}: {e}");
                assert!(!e.contains("is back") && !e.contains("no state"), "{e}");
            }
            assert_eq!(r.app().exists(), is_placed_at(step), "{step}");
            r.assert_settled();
            r.build("").0.unwrap();
            r.assert_settled();
        }
    }
    // The same, and a game's, with journals from before they said whether there was one.
    for first in [true, false] {
        for step in ["copying", "switched"] {
            let r = match first {
                true => Rebuilds::new(false),
                false => Rebuilds::played(false),
            };
            r.build(&format!("kill:{step}")).0.unwrap_err();
            let raw = std::fs::read_to_string(r.journal()).unwrap();
            let old = raw.replace(&format!("\"had\": {}", !first), "\"x\": 1");
            assert_ne!(raw, old);
            std::fs::write(r.journal(), old).unwrap();
            match r.set_up("") {
                Ok(said) => {
                    assert!(!first && r.is_old(), "{step}: {said}");
                    assert_eq!(said.contains("was undone"), step == "switched", "{said}");
                }
                Err(e) => {
                    assert!(first && e.contains("build the game again"), "{step}: {e}");
                    assert!(!e.contains("is back"), "{step}: {e}");
                }
            }
            r.assert_settled();
        }
    }
    // Such a journal, with the app in place and a setup that fails.
    let r = Rebuilds::new(false);
    r.build("kill:app-in-place").0.unwrap_err();
    let raw = std::fs::read_to_string(r.journal()).unwrap();
    assert!(raw.contains("\"had\": false"), "{raw}");
    std::fs::write(r.journal(), raw.replace("\"had\": false", "\"x\": 1")).unwrap();
    std::fs::rename(r.tmp.path().join("runtime"), r.tmp.path().join("away")).unwrap();
    r.set_up("").unwrap_err();
    assert!(r.app().exists(), "nothing to go back to");
}

/// The launcher in `app` as an older gogo made it, which looks for no rebuild.
fn unguard(app: &std::path::Path) {
    let version = macapp::launch::LAUNCHER_VERSION;
    let was = format!("LAUNCHER_VERSION={version}\n");
    patch_launcher(app, &was, "LAUNCHER_VERSION=1\n");
}

/// The new files may have been played with an app that doesn't look for a rebuild: they
/// stay, and only a build goes on from them.
#[test]
fn an_app_without_the_look_keeps_the_new_files() {
    // The app at the journal's path, and one elsewhere.
    for elsewhere in [false, true] {
        for step in ["switched", "app-in-place"] {
            let mut r = Rebuilds::played(false);
            let old = r.app();
            unguard(&old);
            if elsewhere {
                r.opts.out_dir = r.tmp.path().join("other");
                r.any = true;
            }
            r.build(&format!("kill:{step}")).0.unwrap_err();
            std::fs::write(r.root().join("game/new.dat"), "mine").unwrap();
            let journal = std::fs::read(r.journal()).unwrap();
            if step == "app-in-place" {
                std::fs::rename(r.tmp.path().join("runtime"), r.tmp.path().join("away")).unwrap();
            }
            // Run by hand, it doesn't set up what may be half of each.
            let e = r.set_up("").unwrap_err();
            assert!(e.contains(&format!("gogo mac-app {} --yes", r.id)), "{e}");
            let said = match r.set_up_for("", Some(&old)) {
                // That app's own setup goes on as ever.
                Ok(said) => {
                    assert_eq!(step, "switched");
                    said
                }
                Err(e) => {
                    assert_eq!(step, "app-in-place", "{e}");
                    e
                }
            };
            assert!(said.contains("--yes"), "{said}");
            assert_eq!(std::fs::read(r.journal()).unwrap(), journal);
            assert!(r.root().join("game/new.dat").is_file());
            if step == "app-in-place" {
                std::fs::rename(r.tmp.path().join("away"), r.tmp.path().join("runtime")).unwrap();
            }
            let (out, _) = r.build("");
            out.unwrap();
            assert!(r.root().join("game/new.dat").is_file(), "{step}");
        }
    }
    // An installer's game that lost its prefix gets no new one.
    let r = Rebuilds::played(true);
    unguard(&r.app());
    r.build("kill:old-aside").0.unwrap_err();
    let l4 = std::fs::read(r.l4()).unwrap();
    let e = r.set_up("").unwrap_err();
    assert!(e.contains("gogo mac-app <installer.exe> --yes"), "{e}");
    macapp::setup::retarget(r.id, &[("renderer", Some("auto"))]).unwrap_err();
    assert_eq!(std::fs::read(r.l4()).unwrap(), l4);
    assert!(r.journal().exists() && !r.root().join("prefix").exists());
    drop(r);
    // The app asked for looks, another one doesn't: starting it would only be refused.
    let mut r = Rebuilds::played(false);
    unguard(&r.app());
    let old = r.app();
    r.opts.out_dir = r.tmp.path().join("other");
    r.any = true;
    r.build("").0.unwrap();
    std::fs::write(
        r.root().join("portable"),
        format!("stamp=s\nbundle={}\n", old.display()),
    )
    .unwrap();
    r.build("kill:switched").0.unwrap_err();
    let e = r.set_up("").unwrap_err();
    assert!(
        e.contains(&*old.to_string_lossy()) && e.contains("--yes"),
        "{e}"
    );
}

#[test]
fn setup_settles_nothing_it_cant_see_or_that_runs() {
    let mut r = Rebuilds::played(false);
    r.opts.out_dir = r.tmp.path().join("other");
    r.any = true;
    r.build("kill:switched").0.unwrap_err();
    let journal = || std::fs::read(r.journal()).unwrap();
    let before = journal();
    for dir in [r.root(), r.opts.out_dir.clone()] {
        let away = dir.with_extension("away");
        std::fs::rename(&dir, &away).unwrap();
        let e = r.set_up("").unwrap_err();
        assert!(e.contains("connect its disk"), "{e}");
        let lost = format!(
            "gone for good, rebuild the game: gogo mac-app {} --yes",
            r.id
        );
        assert!(e.contains(&lost), "{e}");
        std::fs::rename(&away, &dir).unwrap();
    }
    // A running game, and one on its way.
    for dir in [".launchers", ".starting"] {
        register_as_launcher(&r.root().join(dir));
        let e = r.set_up("").unwrap_err();
        assert!(e.contains("quit it first"), "{e}");
        assert!(r.build("").0.unwrap_err().contains("quit it first"));
        std::fs::remove_dir_all(r.root().join(dir)).unwrap();
    }
    // A build that still runs.
    let l4 = std::fs::read(r.l4()).unwrap();
    let lock = macapp::relocate::lock_game(r.id).unwrap();
    assert!(r.set_up("").unwrap_err().contains("by another process"));
    assert!(
        macapp::setup::retarget(r.id, &[("renderer", Some("wined3d"))]).is_err()
            && std::fs::read(r.l4()).unwrap() == l4
    );
    drop(lock);
    assert_eq!(journal(), before);
    drop(r);
    // Half a copy says nothing about the game, which may run.
    let r = Rebuilds::played(false);
    r.build("kill:copying").0.unwrap_err();
    register_as_launcher(&r.root().join(".launchers"));
    assert!(!macapp::rebuild::unsettled(r.id));
    r.set_up("").unwrap();
    r.assert_saves("copying");
}

/// The folder of the app, or of the game, is gone for good: as setup says, a build goes on.
#[test]
fn a_rebuild_can_be_settled_without_its_folders() {
    for step in ["copying", "switched"] {
        let mut r = Rebuilds::played(false);
        r.opts.out_dir = r.tmp.path().join("other");
        r.any = true;
        r.build(&format!("kill:{step}")).0.unwrap_err();
        std::fs::remove_dir_all(&r.opts.out_dir).unwrap();
        // Half a copy needs nothing there.
        assert_eq!(r.set_up("").is_ok(), step == "copying");
        assert_eq!(r.journal().exists(), step != "copying");
        r.build("").0.unwrap();
        r.assert_settled();
        r.assert_saves(step);
    }
    // One in a library, where a build refuses to go while it isn't there.
    let r = Rebuilds::played(false);
    r.build("kill:switched").0.unwrap_err();
    let root = r.tmp.path().join("library").join(r.id);
    macapp::launch::record_location(r.id, &root).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    let e = r.set_up("").unwrap_err();
    assert!(e.contains(&format!("gogo apps remove {}", r.id)), "{e}");
    r.build("").0.unwrap_err();
    let apps = macapp::apps::list(&r.tmp.path().join("logs")).unwrap();
    let app = apps.iter().find(|a| a.gogid == r.id).unwrap();
    macapp::apps::remove(app, true).unwrap();
    r.build("").0.unwrap();
}

fn copy_tree(from: &std::path::Path, to: &std::path::Path) {
    let mut cp = std::process::Command::new("cp");
    assert!(cp.arg("-R").args([from, to]).status().unwrap().success());
}

/// Make the app at `app` another game's.
fn give_away(app: &std::path::Path, id: &str) {
    let toml = app.join("Contents/Resources/gogo-launch.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    let theirs = text.replace(&format!("\"{id}\""), "\"77\"");
    assert_ne!(text, theirs);
    std::fs::write(toml, theirs).unwrap();
}

#[test]
fn settling_a_rebuild_leaves_another_games_app_alone() {
    // It was built over the new app, of a rebuild and of a first build.
    for first in [false, true] {
        let r = match first {
            true => Rebuilds::new(false),
            false => Rebuilds::played(false),
        };
        r.build("kill:app-in-place").0.unwrap_err();
        give_away(&r.app(), r.id);
        let app = tree_digest(&r.app());
        let journal = std::fs::read(r.journal()).unwrap();
        let e = r.set_up("").unwrap_err();
        assert!(e.contains("isn't this game's app"), "{first}: {e}");
        assert_eq!(tree_digest(&r.app()), app, "{first}");
        assert_eq!(std::fs::read(r.journal()).unwrap(), journal);
    }
    // It is where the old app goes back to.
    let r = Rebuilds::played(false);
    r.build("kill:old-app-aside").0.unwrap_err();
    let new = r.opts.out_dir.join(".Treasure Adventure Game.gogo-new.app");
    copy_tree(&new, &r.app());
    give_away(&r.app(), r.id);
    let (app, root) = (tree_digest(&r.app()), tree_digest(&r.root()));
    let e = r.set_up("").unwrap_err();
    assert!(e.contains("nothing was changed"), "{e}");
    assert_eq!(tree_digest(&r.app()), app);
    assert_eq!(tree_digest(&r.root()), root);
    std::fs::rename(r.app(), r.tmp.path().join("theirs.app")).unwrap();
    r.set_up("").unwrap();
    assert!(r.is_old());
    r.assert_saves("moved away");
    r.assert_settled();
    // It was there before the build, which hadn't come to the apps yet.
    drop(r);
    let mut r = Rebuilds::played(false);
    let old = r.app();
    r.opts.out_dir = r.tmp.path().join("other");
    r.any = true;
    std::fs::create_dir(&r.opts.out_dir).unwrap();
    copy_tree(&old, &r.app());
    give_away(&r.app(), r.id);
    r.build("kill:switched").0.unwrap_err();
    // Setup is due after it, and is for this game's app.
    let l4 = on_this_os("renderer = \"auto\"\n");
    std::fs::write(r.l4(), l4).unwrap();
    let app = tree_digest(&r.app());
    assert!(r.set_up("").unwrap().contains("was undone"));
    assert_eq!(tree_digest(&r.app()), app);
    r.assert_saves("switched");
}

/// A game can write beside its app: until the apps are switched, an app of the old one's
/// hidden name isn't it.
#[test]
fn a_planted_old_app_isnt_put_in_place() {
    for step in ["copying", "old-aside", "app"] {
        let r = Rebuilds::played(false);
        r.build(&format!("kill:{step}")).0.unwrap_err();
        let planted = r.opts.out_dir.join(".Treasure Adventure Game.gogo-old.app");
        copy_tree(&r.app(), &planted);
        unguard(&planted);
        std::fs::write(planted.join("planted"), "").unwrap();
        r.set_up("").unwrap();
        assert!(!r.journal().exists(), "{step}");
        assert!(r.is_old() && !r.app().join("planted").exists(), "{step}");
        assert!(planted.exists(), "{step}");
        r.assert_saves(step);
    }
    // Also where the new app goes to a folder that has none.
    let mut r = Rebuilds::played(false);
    let old = r.app();
    r.opts.out_dir = r.tmp.path().join("other");
    r.any = true;
    r.build("kill:old-aside").0.unwrap_err();
    let planted = r.opts.out_dir.join(".Treasure Adventure Game.gogo-old.app");
    copy_tree(&old, &planted);
    r.set_up("").unwrap();
    assert!(!r.app().exists() && planted.exists());
    r.assert_saves("elsewhere");
}

/// Settling holds the game's lock: it reads small files only, and no links.
#[test]
fn settling_reads_no_large_or_linked_file() {
    let r = Rebuilds::played(false);
    r.build("kill:switched").0.unwrap_err();
    // Not the launcher as gogo wrote it: nothing says that it looks.
    let macos = r.app().join("Contents/MacOS");
    let launcher = std::fs::read_dir(macos).unwrap().next().unwrap().unwrap();
    let was = std::fs::read_to_string(launcher.path()).unwrap();
    let large = was.clone() + &"#".repeat(1 << 20);
    std::fs::write(launcher.path(), large).unwrap();
    let e = r.set_up("").unwrap_err();
    assert!(e.contains("doesn't look for a stopped rebuild"), "{e}");
    std::fs::write(launcher.path(), was).unwrap();
    // A portable app that doesn't look would be refused for.
    let theirs = r.tmp.path().join("theirs.app");
    copy_tree(&r.app(), &theirs);
    unguard(&theirs);
    let marker = r.tmp.path().join("marker");
    std::fs::write(&marker, format!("stamp=s\nbundle={}\n", theirs.display())).unwrap();
    std::os::unix::fs::symlink(&marker, r.root().join("portable")).unwrap();
    // Setup writes it anew.
    let conf = r.root().join("launch.conf");
    std::fs::rename(&conf, r.tmp.path().join("conf")).unwrap();
    std::os::unix::fs::symlink(r.tmp.path().join("conf"), &conf).unwrap();
    r.set_up("").unwrap();
    assert!(r.is_old() && !conf.is_symlink());
}

#[test]
fn retarget_settles_a_killed_rebuild_first() {
    for step in ["switched", "app-in-place"] {
        let r = Rebuilds::played(false);
        r.build(&format!("kill:{step}")).0.unwrap_err();
        let done = macapp::setup::retarget(r.id, &[("renderer", Some("wined3d"))]).unwrap();
        done.setup.unwrap().unwrap();
        r.assert_settled();
        r.assert_saves(step);
        assert_eq!(r.is_old(), step == "switched");
        assert!(std::fs::read_to_string(r.l4()).unwrap().contains("wined3d"));
    }
}

#[test]
fn a_journal_that_cant_be_read_says_what_to_do_by_hand() {
    let r = Rebuilds::played(false);
    r.build("kill:old-aside").0.unwrap_err();
    let raw = std::fs::read_to_string(r.journal()).unwrap();
    for bad in [raw.replace("\"schema\": 1", "\"schema\": 9"), "{".into()] {
        std::fs::write(r.journal(), &bad).unwrap();
        assert!(macapp::rebuild::unsettled(r.id));
        for e in [r.set_up("").unwrap_err(), r.build("").0.unwrap_err()] {
            for part in [
                "game.old-",
                "game.new",
                "newest",
                "don't start the game yet",
            ] {
                assert!(e.contains(part), "{part}: {e}");
            }
        }
        assert_eq!(std::fs::read_to_string(r.journal()).unwrap(), bad);
    }
    // As it says.
    let old = macapp::rebuild::kept(&r.root()).pop().unwrap();
    std::fs::rename(old, r.root().join("game")).unwrap();
    std::fs::remove_file(r.journal()).unwrap();
    r.build("").0.unwrap();
    r.assert_saves("by hand");
}

/// Another app there would make a stopped rebuild look done.
#[test]
fn a_portable_app_isnt_put_where_a_rebuild_left_off() {
    let mut r = Rebuilds::played(false);
    r.build("kill:old-app-aside").0.unwrap_err();
    r.opts.portable = true;
    let e = r.build("").0.unwrap_err();
    assert!(e.contains(&format!("mac-app setup {}", r.id)), "{e}");
    r.opts.portable = false;
    r.set_up("").unwrap();
    assert!(r.is_old());
}

// — a start beside a rebuild, or after one that was killed (#1252) —

/// What the launcher says: the lock is held, a rebuild stopped, or it can't tell.
const HELD: &str = "gogo is working on this game";
const STOPPED: &str = "stopped before it was done. Run: gogo mac-app setup";
const UNKNOWN: &str = "is running, or stopped before it was done. If none is running";

/// Whether a build killed at `step` had moved nothing of the old game.
fn only_copied(step: &str, installer: bool) -> bool {
    step == "copying" || (!installer && ["recorded", "carried"].contains(&step))
}

impl Rebuilds {
    fn hidden(&self, what: &str) -> std::path::PathBuf {
        let name = format!(".Treasure Adventure Game.gogo-{what}.app");
        self.opts.out_dir.join(name)
    }

    /// Records in `.starting/` or `.launchers/`.
    fn records(&self, dir: &str) -> usize {
        std::fs::read_dir(self.root().join(dir)).map_or(0, |d| d.count())
    }

    fn launcher(&self, app: &std::path::Path) -> std::process::Command {
        // A portable app looks for gogo's folder here.
        let library = self.tmp.path().join("mac/Library");
        if !library.exists() {
            std::fs::create_dir_all(library.join("Application Support")).unwrap();
            let state = library.join("Application Support/gogo");
            std::os::unix::fs::symlink(self.tmp.path().join("home"), state).unwrap();
        }
        let alert = self.tmp.path().join("alert");
        let script = format!(
            "#!/bin/sh\nprintf '%s' \"$2\" >'{0}.text'\nls '{1}/.starting' >'{0}.starting' 2>/dev/null\n",
            alert.display(),
            self.root().display()
        );
        write_exec(&alert, &script);
        for end in ["text", "starting"] {
            let _ = std::fs::remove_file(alert.with_extension(end));
        }
        let mut cmd =
            std::process::Command::new(app.join("Contents/MacOS/Treasure Adventure Game"));
        cmd.env_clear()
            .env("HOME", self.tmp.path().join("mac"))
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("GOGO_LAUNCHER_DIALOG", alert)
            .env("GOGO_EARLY_EXIT_SECS", "0")
            .env("GOGO_LAUNCHER_STARTED", self.tmp.path().join("mark"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        cmd
    }

    /// How a start ended: the game ran, or what the alert said. No record of it is left,
    /// and none was there while the alert showed.
    fn ended(&self, mut launcher: std::process::Child) -> Result<(), String> {
        let code = launcher.wait().unwrap().code();
        let ran = self.tmp.path().join("mark").exists();
        assert_eq!(self.records(".starting") + self.records(".launchers"), 0);
        let text = |end| std::fs::read_to_string(self.tmp.path().join(end));
        if ran {
            assert_eq!(code, Some(0));
            assert!(text("alert.text").is_err());
            return Ok(());
        }
        assert_eq!(code, Some(1));
        assert_eq!(text("alert.starting").unwrap(), "", "still recorded");
        Err(text("alert.text").unwrap())
    }

    fn start(&self, app: &std::path::Path) -> Result<(), String> {
        self.ended(self.launcher(app).spawn().unwrap())
    }

    /// The launcher in `app` waits where `at` is in it, until [`Self::go`].
    fn pause(&self, app: &std::path::Path, at: &str) {
        let (here, go) = (self.tmp.path().join("here"), self.tmp.path().join("go"));
        for file in [&here, &go] {
            let _ = std::fs::remove_file(file);
        }
        let wait = format!(
            "\n: >'{}'; while [ ! -e '{}' ]; do sleep 0.05; done\n",
            here.display(),
            go.display()
        );
        patch_launcher(app, &at.replace('|', ""), &at.replace('|', &wait));
    }

    fn paused(&self) {
        assert!(wait_until(20, || self.tmp.path().join("here").exists()));
    }

    fn go(&self) {
        std::fs::write(self.tmp.path().join("go"), "").unwrap();
    }

    /// The play sessions and the run logs, which a refused start doesn't add to.
    fn played_log(&self) -> Vec<(String, Vec<u8>)> {
        let logs = self.tmp.path().join("mac/Library/Logs/gogo").join(self.id);
        let mut all = tree_digest(&logs);
        all.retain(|(name, _)| name != "launch.log");
        all
    }
}

/// Killed at any step: the game starts only while nothing of it has moved, and again once
/// setup has settled it, with every save.
fn a_start_after_a_killed_rebuild(installer: bool) {
    for step in STEPS.into_iter().filter(|s| passes(s, installer)) {
        let r = Rebuilds::played(installer);
        r.start(&r.app()).unwrap();
        let log = r.played_log();
        assert!(log.iter().any(|(name, _)| name == "sessions"), "{log:?}");
        r.build(&format!("kill:{step}")).0.unwrap_err();
        let left = [r.app(), r.hidden("old")];
        let app = left.iter().find(|app| app.exists()).unwrap();
        let before = tree_digest(&r.root());
        match r.start(app) {
            Ok(()) => assert!(only_copied(step, installer), "{step}"),
            Err(said) => {
                assert!(!only_copied(step, installer), "{step}: {said}");
                let command = format!("{STOPPED} {}.", r.id);
                assert!(said.contains(&command), "{step}: {said}");
                assert_eq!(r.played_log(), log, "{step}");
                let mut now = tree_digest(&r.root());
                now.retain(|(name, _)| name != ".starting/");
                let mut before = before;
                before.retain(|(name, _)| name != ".starting/");
                assert_eq!(now, before, "{step}");
            }
        }
        r.set_up("").unwrap_or_else(|e| panic!("{step}: {e}"));
        r.assert_settled();
        r.start(&r.app()).unwrap_or_else(|e| panic!("{step}: {e}"));
        if installer && is_placed_at(step) {
            assert_eq!(r.find("save.dat").len(), 2, "{step}");
        } else {
            r.assert_saves(step);
        }
    }
}

#[test]
fn a_start_after_a_killed_depot_rebuild() {
    a_start_after_a_killed_rebuild(false);
}

#[test]
fn a_start_after_a_killed_installer_rebuild() {
    a_start_after_a_killed_rebuild(true);
}

/// The lock says that gogo is at work, whatever the journal says; one that a killed
/// process left behind doesn't.
#[test]
fn no_start_while_the_games_lock_is_held() {
    for step in ["", "copying", "switched", "app-in-place"] {
        let r = Rebuilds::played(false);
        if !step.is_empty() {
            r.build(&format!("kill:{step}")).0.unwrap_err();
        }
        let lock = macapp::relocate::lock_game(r.id).unwrap();
        let said = r.start(&r.app()).unwrap_err();
        assert!(said.contains(HELD), "{step}: {said}");
        drop(lock);
        let free = r.start(&r.app());
        assert_eq!(free.is_ok(), ["", "copying"].contains(&step), "{free:?}");
    }
    let r = Rebuilds::played(false);
    let lock = r.tmp.path().join(format!("home/game-moves/{}.lock", r.id));
    // As flock numbers them: 6 is gogo's, 5 another launcher's.
    for (how, held) in [("6", true), ("5", false)] {
        let mut holder = std::process::Command::new("/usr/bin/perl")
            .args([
                "-e",
                "open(my $f, '<', $ARGV[0]); flock($f, $ARGV[1]) or die; $| = 1; print 'x'; \
                 sleep 60",
            ])
            .arg(&lock)
            .arg(how)
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        use std::io::Read as _;
        let out = holder.stdout.as_mut().unwrap();
        out.read_exact(&mut [0]).unwrap();
        let start = r.start(&r.app());
        assert_eq!(start.is_err_and(|e| e.contains(HELD)), held, "{how}");
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert!(lock.is_file());
        r.start(&r.app()).unwrap();
    }
}

/// The launcher came first: it has seen that the lock is free, and a rebuild sees it.
#[test]
fn a_rebuild_sees_a_start_that_came_first() {
    let r = Rebuilds::played(false);
    let app = r.app();
    // Right after its look, and in its own setup, which takes the lock itself.
    for at in [
        "lock\")\"|\n    if [ \"$lock\" = held ]",
        "\"$want\" != \"$STAMP\" ]; then|\n",
    ] {
        let own_setup = at.contains("STAMP");
        if own_setup {
            std::fs::write(r.l4(), on_this_os("renderer = \"auto\"\n")).unwrap();
        }
        let script = app.join("Contents/MacOS/Treasure Adventure Game");
        let was = std::fs::read(&script).unwrap();
        r.pause(&app, at);
        let launcher = r.launcher(&app).spawn().unwrap();
        r.paused();
        let e = r.build("").0.unwrap_err();
        assert!(e.contains("is being started"), "{e}");
        if own_setup {
            r.set_up_for("", Some(&app)).unwrap();
        }
        r.go();
        r.ended(launcher).unwrap();
        assert!(r.is_old());
        std::fs::write(script, was).unwrap();
    }
    r.build("").0.unwrap();
}

/// The rebuild came first: it waits for a launcher that is about to see its lock.
#[test]
fn a_start_sees_a_rebuild_that_came_first() {
    let r = Rebuilds::played(false);
    let look = "    lock=\"$(lock_state \"$STATE_ROOT/game-moves/$GOGID.lock\")\"\n";
    let wait =
        format!("    while :; do\n{look}[ \"$lock\" = held ] && break; sleep 0.05\n    done\n");
    patch_launcher(&r.app(), look, &wait);
    let launcher = r.launcher(&r.app()).spawn().unwrap();
    assert!(wait_until(20, || r.records(".starting") == 1));
    r.build("").0.unwrap();
    assert!(r.ended(launcher).unwrap_err().contains(HELD));
    r.start(&r.app()).unwrap();
}

/// From `.starting/` to `.launchers/`, it is always in one of them.
#[test]
fn a_start_is_recorded_all_the_way() {
    let r = Rebuilds::played(false);
    r.pause(&r.app(), "\nregister_launch() {|\n");
    let hold = r.tmp.path().join("pid");
    // Each of its steps takes a while.
    patch_launcher(
        &r.app(),
        "    put_record \"$LIVE_DIR\"",
        "    sleep 0.5; put_record \"$LIVE_DIR\"",
    );
    let mut launcher = r.launcher(&r.app());
    let mut launcher = launcher.env("FAKE_WINE_HANG", &hold).spawn().unwrap();
    r.paused();
    r.go();
    let until = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let starting = r.records(".starting");
        let running = r.records(".launchers");
        assert!(starting + running > 0, "in neither");
        if running == 1 && starting == 0 {
            break;
        }
        assert!(std::time::Instant::now() < until);
    }
    let e = r.build("").0.unwrap_err();
    assert!(e.contains("is running"), "{e}");
    assert!(wait_until(20, || hold.exists()));
    std::process::Command::new("kill")
        .arg(launcher.id().to_string())
        .status()
        .unwrap();
    launcher.wait().unwrap();
    assert_eq!(r.records(".starting") + r.records(".launchers"), 0);
}

/// The app was replaced after the launcher in the old one had begun.
#[test]
fn a_start_of_a_replaced_app_is_refused() {
    let r = Rebuilds::played(false);
    // Before it records itself.
    r.pause(&r.app(), "\n|register_start\ncheck_rebuild\n");
    let launcher = r.launcher(&r.app()).spawn().unwrap();
    r.paused();
    r.build("").0.unwrap();
    r.go();
    let said = r.ended(launcher).unwrap_err();
    assert!(said.contains("just replaced this app"), "{said}");
    r.start(&r.app()).unwrap();
}

/// What can't be looked at or written stops a start only when a rebuild is recorded.
#[test]
fn a_start_that_cant_try_the_lock_or_be_recorded() {
    let r = Rebuilds::played(false);
    let app = r.app();
    let script = app.join("Contents/MacOS/Treasure Adventure Game");
    let was = std::fs::read(&script).unwrap();
    let perl = "/usr/bin/env -i /usr/bin/perl -e 'alarm 10;";
    patch_launcher(&app, perl, "/usr/bin/env -i /nowhere/perl -e 'alarm 10;");
    r.start(&app).unwrap();
    // Nor can the record be written, as on a full disk.
    use std::os::unix::fs::PermissionsExt as _;
    let mode = |mode| {
        let mode = std::fs::Permissions::from_mode(mode);
        std::fs::set_permissions(r.root().join(".starting"), mode).unwrap();
    };
    mode(0o555);
    r.start(&app).unwrap();
    let log = r.tmp.path().join("mac/Library/Logs/gogo");
    let log = std::fs::read_to_string(log.join(r.id).join("launch.log")).unwrap();
    assert!(log.contains("could not record this start"), "{log}");
    mode(0o755);
    r.build("kill:copying").0.unwrap_err();
    assert!(r.start(&app).unwrap_err().contains(UNKNOWN));
    std::fs::write(&script, was).unwrap();
    r.start(&app).unwrap();
    // Without its file, it was never locked.
    let lock = format!("home/game-moves/{}.lock", r.id);
    std::fs::remove_file(r.tmp.path().join(lock)).unwrap();
    r.start(&app).unwrap();
    // Not as this gogo writes it: a game's own text in it is no line of its own.
    let raw = std::fs::read_to_string(r.journal()).unwrap();
    for bad in [
        raw.replace("\"schema\": 1", "\"schema\": 2"),
        raw.replace(
            "  \"stage\": \"copying\",",
            "  \"stage\": \"later\",\n    \"stage\": \"copying\",",
        ),
        String::new(),
    ] {
        assert_ne!(bad, raw);
        std::fs::write(r.journal(), bad).unwrap();
        assert!(r.start(&app).unwrap_err().contains(STOPPED));
    }
    std::fs::remove_file(r.journal()).unwrap();
    std::os::unix::fs::symlink("nowhere", r.journal()).unwrap();
    assert!(r.start(&app).unwrap_err().contains(STOPPED));
}

/// Every other alert comes after the record of the start is gone, too.
#[test]
fn no_start_is_recorded_while_an_alert_shows() {
    let r = Rebuilds::played(false);
    let app = r.app();
    // Its Wine, its folder, its prefix.
    let runtime = r.tmp.path().join("runtime");
    std::fs::rename(&runtime, r.tmp.path().join("away")).unwrap();
    assert!(r.start(&app).unwrap_err().contains("is not installed"));
    std::fs::rename(r.tmp.path().join("away"), &runtime).unwrap();
    std::fs::rename(r.root().join("game"), r.root().join("other")).unwrap();
    assert!(r.start(&app).unwrap_err().contains("is missing"));
    std::fs::rename(r.root().join("other"), r.root().join("game")).unwrap();
    std::fs::rename(r.root().join("prefix"), r.root().join("other")).unwrap();
    assert!(r.start(&app).unwrap_err().contains("prefix is missing"));
}

/// The game's disk isn't connected: a stopped rebuild is said, and no folder made.
#[test]
fn a_start_without_the_games_disk() {
    let r = Rebuilds::played(false);
    let root = r.tmp.path().join("library").join(r.id);
    macapp::launch::record_location(r.id, &root).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
    assert!(r.start(&r.app()).unwrap_err().contains("prefix is missing"));
    std::fs::write(r.journal(), "{}").unwrap();
    assert!(r.start(&r.app()).unwrap_err().contains(STOPPED));
    assert!(!root.exists());
}

/// A portable app shares the game's dir. Where there is no gogo, it starts as before.
#[test]
fn a_portable_app_looks_too() {
    let mut r = Rebuilds::played(false);
    r.opts.out_dir = r.tmp.path().join("portable");
    r.opts.portable = true;
    r.build("").0.unwrap();
    let app = r.app();
    r.start(&app).unwrap();
    r.opts.portable = false;
    r.opts.out_dir = r.tmp.path().join("out");
    r.build("kill:copying").0.unwrap_err();
    r.start(&app).unwrap();
    r.build("kill:switched").0.unwrap_err();
    assert!(r.start(&app).unwrap_err().contains(STOPPED));
    let lock = macapp::relocate::lock_game(r.id).unwrap();
    assert!(r.start(&app).unwrap_err().contains(HELD));
    drop(lock);
    r.set_up("").unwrap();
    r.start(&app).unwrap();
    r.assert_saves("portable");
    let home = r.tmp.path().join("another mac");
    let mut launcher = r.launcher(&app);
    let out = launcher.env("HOME", &home).status().unwrap();
    assert!(out.success() && r.tmp.path().join("mark").exists());
    let state = home.join("Library/Application Support/gogo");
    assert!(state.join("games").join(r.id).join("game").is_dir());
    assert_eq!(std::fs::read_dir(state).unwrap().count(), 1);
}

/// An app from before this looks for nothing: it starts what a killed rebuild left, and so
/// setup puts nothing back under it. The first rebuild that gets done makes one that looks.
#[test]
fn an_app_from_before_starts_beside_a_rebuild() {
    let r = Rebuilds::played(false);
    unguard(&r.app());
    patch_launcher(
        &r.app(),
        "\nregister_start\ncheck_rebuild\n",
        "\nME_START=\"$(proc_start $$)\"\n",
    );
    r.build("kill:switched").0.unwrap_err();
    r.start(&r.app()).unwrap();
    std::fs::write(r.root().join("game/new.dat"), "mine").unwrap();
    assert!(r.set_up("").unwrap_err().contains("--yes"));
    r.build("").0.unwrap();
    assert!(r.root().join("game/new.dat").is_file());
    r.assert_saves("rebuilt");
    r.build("kill:switched").0.unwrap_err();
    assert!(r.start(&r.app()).unwrap_err().contains(STOPPED));
    r.set_up("").unwrap();
    r.start(&r.app()).unwrap();
}

/// With no folder of the game there, a start can't be recorded in it. Once there is one, it
/// is, and the launcher looks again.
#[test]
fn a_start_that_makes_the_games_folder_is_recorded() {
    let r = Rebuilds::played(false);
    let away = r.tmp.path().join("away");
    std::fs::rename(r.root(), &away).unwrap();
    // As the launcher's own setup, with a rebuild right after it.
    let gogo = format!(
        "#!/bin/sh\nmv '{}' '{}'\nprintf '{{}}' >'{}'\n",
        away.display(),
        r.root().display(),
        r.journal().display()
    );
    write_exec(&r.tmp.path().join("no-such-gogo"), &gogo);
    assert!(r.start(&r.app()).unwrap_err().contains(STOPPED));
    drop(r);
    // A portable app makes the folder itself.
    let mut r = Rebuilds::new(false);
    r.opts.portable = true;
    r.build("").0.unwrap();
    r.pause(&r.app(), "lock\")\"|\n    if [ \"$lock\" = held ]");
    let launcher = r.launcher(&r.app()).spawn().unwrap();
    r.paused();
    assert_eq!(r.records(".starting"), 1);
    r.go();
    r.ended(launcher).unwrap();
}

/// The game can write where the launcher keeps its records: nothing found there is written
/// through, waited for or deleted elsewhere, and a rebuild still sees the start.
#[test]
fn a_games_own_files_dont_get_in_the_way_of_a_start() {
    let r = Rebuilds::played(false);
    let app = r.app();
    let script = app.join("Contents/MacOS/Treasure Adventure Game");
    let was = std::fs::read(&script).unwrap();
    let theirs = r.tmp.path().join("theirs");
    std::fs::create_dir(&theirs).unwrap();
    std::fs::write(theirs.join("file"), "keep").unwrap();
    for dir in [".starting", ".launchers"] {
        let here = r.root().join(dir);
        for plant in [
            "mkdir -p \"$D\"; mkfifo \"$D/$$\"",
            "mkdir -p \"$D\"; ln -s \"$T/file\" \"$D/$$\"",
            "mkdir -p \"$D/$$/x\"",
            "ln -s \"$T\" \"$D\"",
            "ln -s nowhere \"$D\"",
            ": >\"$D\"",
        ] {
            let _ = std::fs::remove_file(&here);
            let _ = std::fs::remove_dir_all(&here);
            // Under the launcher's own pid, right before it writes there.
            let plant = format!("D='{}' T='{}'; {plant}\n", here.display(), theirs.display());
            let before = match dir {
                ".starting" => "register_start\ncheck_rebuild\n",
                _ => "register_launch\nrecord_start\n",
            };
            patch_launcher(&app, before, &format!("{plant}{before}"));
            let after = match dir {
                ".starting" => "lock\")\"|\n    if [ \"$lock\" = held ]",
                _ => "register_launch\n|record_start\n",
            };
            r.pause(&app, after);
            let mut launcher = r.launcher(&app).spawn().unwrap();
            if !wait_until(20, || r.tmp.path().join("here").exists()) {
                launcher.kill().unwrap();
                panic!("it hangs: {plant}");
            }
            assert!(!here.is_symlink() && r.records(dir) == 1, "{plant}");
            let e = r.build("").0.unwrap_err();
            let seen = ["is being started", "is running"];
            assert!(seen.iter().any(|s| e.contains(s)), "{plant}: {e}");
            r.go();
            r.ended(launcher).unwrap();
            std::fs::write(&script, &was).unwrap();
        }
    }
    assert_eq!(tree_digest(&theirs), [("file".into(), b"keep".to_vec())]);
    // Put there while the game runs: a file of the launcher's pid isn't its record.
    for dir in [".starting", ".launchers"] {
        let here = r.root().join(dir);
        let plant = format!(
            "register_launch\nrm -rf '{0}'; ln -s '{1}' '{0}'; : >'{1}'/$$\nrecord_start\n",
            here.display(),
            theirs.display()
        );
        patch_launcher(&app, "register_launch\nrecord_start\n", &plant);
        assert!(r.launcher(&app).status().unwrap().success());
        assert_eq!(tree_digest(&theirs).len(), 2, "{dir}");
        std::fs::remove_file(&here).unwrap();
        std::fs::remove_dir_all(&theirs).unwrap();
        std::fs::create_dir(&theirs).unwrap();
        std::fs::write(theirs.join("file"), "keep").unwrap();
        std::fs::write(&script, &was).unwrap();
    }
    // Nor are they, or a file that is no record, taken for dead launchers' records when the
    // launcher is stopped.
    let here = r.root().join(".launchers");
    let (dir, to) = (here.display(), theirs.display());
    // Named as a record is.
    std::fs::write(theirs.join("1"), "keep").unwrap();
    let kept = |name: &str| (name.to_string(), b"keep".to_vec());
    for plant in [
        format!("rm -rf '{dir}'; ln -s '{to}' '{dir}'"),
        format!("cp '{to}/file' '{dir}/file'"),
    ] {
        let plant = format!("register_launch\n{plant}\nrecord_start\n");
        patch_launcher(&app, "register_launch\nrecord_start\n", &plant);
        let hold = r.tmp.path().join("pid");
        let _ = std::fs::remove_file(&hold);
        let mut launcher = r.launcher(&app);
        let mut launcher = launcher.env("FAKE_WINE_HANG", &hold).spawn().unwrap();
        assert!(wait_until(20, || hold.exists()));
        send("TERM", &launcher.id().to_string());
        launcher.wait().unwrap();
        assert_eq!(tree_digest(&theirs), [kept("1"), kept("file")]);
        assert!(here.join("file").is_file());
        std::fs::write(&script, &was).unwrap();
        std::fs::remove_file(&here)
            .or_else(|_| std::fs::remove_dir_all(&here))
            .unwrap();
    }
}

/// A refused start makes no folder where the game's disk goes: setup would take it for the
/// game, and find nothing to go back to.
#[test]
fn a_refused_portable_start_makes_no_folder_for_the_games_disk() {
    let mut r = Rebuilds::played(false);
    r.opts.out_dir = r.tmp.path().join("portable");
    r.opts.portable = true;
    r.build("").0.unwrap();
    let app = r.app();
    r.opts.portable = false;
    r.opts.out_dir = r.tmp.path().join("out");
    r.build("kill:switched").0.unwrap_err();
    let disk = r.tmp.path().join("disk");
    macapp::launch::record_location(r.id, &disk.join(r.id)).unwrap();
    std::fs::remove_dir_all(&disk).unwrap();
    assert!(r.start(&app).unwrap_err().contains(STOPPED));
    assert!(!disk.exists());
    assert!(r.set_up("").unwrap_err().contains("connect its disk"));
    assert!(r.journal().exists());
    // A rebuild that begins after its look, when it couldn't be recorded yet, is seen once
    // it has made the folder.
    let script = app.join("Contents/MacOS/Treasure Adventure Game");
    let was = std::fs::read(&script).unwrap();
    let journal = std::fs::read(r.journal()).unwrap();
    std::fs::remove_file(r.journal()).unwrap();
    r.pause(&app, "\nregister_start\ncheck_rebuild\n|want=");
    let launcher = r.launcher(&app).spawn().unwrap();
    r.paused();
    std::fs::write(r.journal(), journal).unwrap();
    r.go();
    assert!(r.ended(launcher).unwrap_err().contains(STOPPED));
    std::fs::write(&script, was).unwrap();
    std::fs::remove_dir_all(&disk).unwrap();
    // With no rebuild it makes the folder, as ever, and is recorded in it.
    std::fs::remove_file(r.journal()).unwrap();
    r.pause(&app, "|register_launch\nrecord_start\n");
    let launcher = r.launcher(&app).spawn().unwrap();
    r.paused();
    let records = std::fs::read_dir(disk.join(r.id).join(".starting")).unwrap();
    assert_eq!(records.count(), 1);
    r.go();
    r.ended(launcher).unwrap();
}

/// A title is text, whatever it starts with: osascript would run what follows a `-e`.
#[test]
fn a_title_is_no_option_of_an_alert() {
    let r = Rebuilds::played(false);
    let app = r.app();
    let fake = r.tmp.path().join("osascript");
    let args = r.tmp.path().join("args");
    let text = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" >'{}'\n", args.display());
    write_exec(&fake, &text);
    let script = app.join("Contents/MacOS/Treasure Adventure Game");
    let launcher = std::fs::read_to_string(&script).unwrap();
    assert_eq!(launcher.matches("/usr/bin/osascript").count(), 2);
    let launcher = launcher.replace("/usr/bin/osascript", &fake.display().to_string());
    std::fs::write(&script, launcher).unwrap();
    for conf in [
        app.join("Contents/Resources/launch.conf"),
        r.root().join("launch.conf"),
    ] {
        let titled = std::fs::read_to_string(&conf).unwrap() + "\nTITLE='-e beep'\n";
        std::fs::write(conf, titled).unwrap();
    }
    // The message about a quick end, then the alert about a refused start.
    for refused in [false, true] {
        let _lock = refused.then(|| macapp::relocate::lock_game(r.id).unwrap());
        let mut launcher = r.launcher(&app);
        launcher.env_remove("GOGO_LAUNCHER_DIALOG");
        launcher.env("GOGO_EARLY_EXIT_SECS", "60").status().unwrap();
        let args = std::fs::read_to_string(&args).unwrap();
        assert!(args.contains("\nend run\n--\n-e beep\n"), "{args}");
    }
}

/// The one earlier version of the game's files that is left, and what is in it.
fn left(r: &Rebuilds) -> (String, Vec<(String, Vec<u8>)>) {
    let kept = macapp::rebuild::kept(&r.root());
    assert_eq!(kept.len(), 1, "{kept:?}");
    let files = tree_digest(&kept[0]).into_iter();
    (
        kept[0].to_string_lossy().into_owned(),
        files.filter(|(rel, _)| !rel.ends_with('/')).collect(),
    )
}

#[test]
fn a_save_written_to_the_old_game_during_the_rebuild_is_kept() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    std::fs::write(r.depot("same.ini"), "v1").unwrap();
    r.ok();
    std::fs::write(r.game("slot.sav"), "early").unwrap();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    // The game was still writing.
    r.support(
        "cd \"$(pwd -P)\"/../game.old-*; for f in new.sav slot.sav set.ini same.ini; do echo late > $f; done",
    );
    let said = r.ok();
    for name in ["new.sav", "slot.sav", "same.ini"] {
        assert_eq!(r.read(name), "late\n", "{name}");
    }
    assert_eq!(r.read("set.ini"), "version 2");
    // The second one was there by the time the support installer was done.
    let aside = pairs(&[
        ("game/set.ini", "late\n"),
        ("overwritten/slot.sav", "early"),
    ]);
    assert_eq!(r.aside(), aside);
    let named = format!(
        "put 1 file of the old game's folder aside in {}",
        r.asides().display()
    );
    assert!(said.contains(&named), "{said}");
    assert!(
        said.contains("brought along 2 files that had changed"),
        "{said}"
    );
    assert!(macapp::rebuild::kept(&r.root()).is_empty());
}

#[test]
fn a_kill_while_the_old_game_is_deleted_leaves_the_rest_for_good() {
    for step in ["clean-found", "clean-0", "clean-1"] {
        let r = Rebuilds::new(false);
        r.ok();
        std::fs::write(r.game("a.sav"), "mine").unwrap();
        let whole = tree_digest(&r.game(""));
        r.build(&format!("kill:{step}")).0.unwrap_err();
        let (name, files) = left(&r);
        let begun = step != "clean-found";
        assert_eq!(name.contains("/game.rest-"), begun, "{step}");
        assert_eq!(tree_digest(name.as_ref()) == whole, step != "clean-1");
        // The build was done. What the player deletes from now on stays deleted.
        assert!(!r.journal().exists());
        std::fs::remove_file(r.game("a.sav")).unwrap();
        for _ in 0..2 {
            let said = r.ok();
            assert!(!r.game("a.sav").exists(), "{step}");
            assert_eq!(left(&r), (name.clone(), files.clone()), "{step}");
            assert!(said.contains(&name), "{said}");
            let part = said.contains("only what was left of one, not a whole game");
            assert_eq!(part, begun, "{said}");
        }
    }
}

/// Setup after a kill at the end of a rebuild: the old game is whole, or never a game again.
#[test]
fn setup_deletes_nothing_of_the_old_game_and_never_brings_a_part_of_it_back() {
    for step in ["closing", "clean-found", "clean-0", "clean-1"] {
        let r = Rebuilds::new(false);
        r.ok();
        std::fs::write(r.game("a.sav"), "mine").unwrap();
        let whole = tree_digest(&r.game(""));
        r.build(&format!("kill:{step}")).0.unwrap_err();
        // Only a kill before the clean-up leaves something to settle.
        assert_eq!(r.journal().exists(), step == "closing");
        let now = tree_digest(&r.game(""));
        let (name, files) = left(&r);
        let begun = matches!(step, "clean-0" | "clean-1");
        assert_eq!(name.contains("/game.rest-"), begun, "{step}");
        assert_eq!(tree_digest(name.as_ref()) == whole, step != "clean-1");

        let said = r.set_up("").unwrap();
        r.assert_settled();
        assert_eq!(said.contains(&name), step == "closing", "{step}: {said}");
        assert!(tree_digest(&r.game("")) == now, "{step}");
        assert_eq!(left(&r), (name.clone(), files.clone()), "{step}");

        // Going back from a later rebuild takes that one's old game, not what is left.
        r.build("kill:switched").0.unwrap_err();
        let said = r.set_up("").unwrap();
        assert!(said.contains("was undone"), "{step}: {said}");
        assert!(tree_digest(&r.game("")) == now, "{step}");
        let kept = macapp::rebuild::kept(&r.root());
        assert_eq!(kept.len(), 2, "{step}: {kept:?}");
        assert!(kept.iter().any(|p| p.to_string_lossy() == name), "{step}");
        assert!(
            kept.iter()
                .any(|p| p.to_string_lossy().contains("/game.failed-"))
        );
    }

    // When setup can't finish it, the whole old game comes back.
    let r = Rebuilds::new(false);
    r.ok();
    std::fs::write(r.game("a.sav"), "mine").unwrap();
    let whole = tree_digest(&r.game(""));
    r.build("kill:closing").0.unwrap_err();
    std::fs::rename(r.tmp.path().join("runtime"), r.tmp.path().join("away")).unwrap();
    assert!(r.set_up("").unwrap().contains("was undone"));
    assert!(tree_digest(&r.game("")) == whole);
}

/// The journal is gone by then: the lock alone keeps the game from starting.
#[test]
fn no_start_while_the_old_game_is_deleted() {
    for step in ["replacing", "clean-found", "clean-0", "clean-1"] {
        let r = Rebuilds::new(false);
        std::fs::write(r.depot("set.ini"), "v1").unwrap();
        r.ok();
        std::fs::write(r.game("a.sav"), "mine").unwrap();
        // So that a file in the new game is replaced.
        r.support("cd \"$(pwd -P)\"/../game.old-*; echo late > set.ini");
        let launcher = r.launcher(&r.app());
        let envs = launcher.get_envs().filter_map(|(k, v)| Some((k, v?)));
        let envs: Vec<String> = envs
            .map(|(k, v)| format!("'{}={}'", k.to_string_lossy(), v.to_string_lossy()))
            .collect();
        let code = r.tmp.path().join("code");
        let start = format!(
            "test ! -e '{}' || exit 1; env -i {} '{}' >/dev/null 2>&1; echo $? >'{}'",
            r.journal().display(),
            envs.join(" "),
            launcher.get_program().to_string_lossy(),
            code.display()
        );
        // SAFETY: env mutation under ENV_LOCK, held by `r`.
        unsafe { std::env::set_var("GOGO_TEST_RUN", start) };
        let (out, said) = r.build(&format!("run:{step}"));
        unsafe { std::env::remove_var("GOGO_TEST_RUN") };
        out.unwrap_or_else(|e| panic!("{step}: {e}\n{said}"));
        assert_eq!(std::fs::read_to_string(code).unwrap(), "1\n", "{step}");
        assert!(!r.tmp.path().join("mark").exists(), "{step}");
        let alert = std::fs::read_to_string(r.tmp.path().join("alert.text")).unwrap();
        assert!(alert.contains(HELD), "{step}: {alert}");
        // The try didn't get in the way of the clean-up either.
        assert_eq!(r.records(".starting"), 0, "{step}");
        assert_eq!(r.read("set.ini"), "late\n", "{step}: {said}");
        assert_eq!(r.read("a.sav"), "mine", "{step}");
        assert!(
            macapp::rebuild::kept(&r.root()).is_empty(),
            "{step}: {said}"
        );
        r.start(&r.app()).unwrap_or_else(|e| panic!("{step}: {e}"));
    }
}

#[test]
fn an_old_game_without_gogos_record_stays_whole() {
    for forged in [false, true] {
        let r = Rebuilds::new(false);
        r.ok();
        let record = r.game(".gogo-files.json");
        match forged {
            true => std::fs::write(&record, r.read(".gogo-files.json") + " ").unwrap(),
            false => std::fs::remove_file(&record).unwrap(),
        }
        let whole = tree_digest(&r.game(""));
        let said = r.ok();
        let (name, _) = left(&r);
        assert!(name.contains("/game.old-") && tree_digest(name.as_ref()) == whole);
        assert!(
            said.contains("nothing was deleted from the old game's folder: gogo has no record"),
            "{said}"
        );
    }
}

#[test]
fn what_may_be_a_save_made_beside_the_installer_is_never_deleted() {
    let r = Rebuilds::new(false);
    r.support("echo save > slot.sav; echo same > opt.ini");
    r.ok();
    r.support("echo other > slot.sav; echo same > opt.ini");
    let said = r.ok();
    let (name, files) = left(&r);
    let names: Vec<_> = files.iter().map(|(rel, _)| &**rel).collect();
    assert_eq!(names, [RECORD, ".gogo-files.json", "slot.sav"]);
    assert_eq!(files[2].1, b"save\n");
    assert!(
        said.contains(&format!("What gogo isn't sure about stays in {name}")),
        "{said}"
    );

    // The same after a kill beside it, when it can be anyone's.
    drop(r);
    let r = Rebuilds::new(false);
    r.support("echo save > slot.sav");
    r.build("kill:support").0.unwrap_err();
    r.build("kill:started").0.unwrap_err();
    r.support("echo other > slot.sav");
    r.ok();
    // It stays there too: only the comparison put it aside.
    assert_eq!(r.aside(), pairs(&[("game/slot.sav", "save\n")]));
    assert_eq!(left(&r).1[2], ("slot.sav".into(), b"save\n".to_vec()));
}

#[test]
fn nothing_is_deleted_while_the_game_runs() {
    let r = Rebuilds::new(false);
    r.ok();
    let whole = tree_digest(&r.game(""));
    let (ready, launchers) = (r.tmp.path().join("ready"), r.root().join(".launchers"));
    register_as_launcher(&ready);
    // Nothing is written into a game that runs, so the late save stays in the old one.
    r.support(&format!(
        "cp -R '{}' '{}'; cd \"$(pwd -P)\"/../game.old-*; echo late > late.sav",
        ready.display(),
        launchers.display()
    ));
    let (out, said) = r.build("");
    std::fs::remove_dir_all(&launchers).unwrap();
    out.unwrap_or_else(|e| panic!("{e}\n{said}"));
    assert!(!r.game("late.sav").exists() && said.contains("isn't in the new one"));
    std::fs::remove_file(std::path::Path::new(&left(&r).0).join("late.sav")).unwrap();
    assert!(tree_digest(left(&r).0.as_ref()) == whole);
    assert!(
        said.contains("nothing was deleted from the old game's folder: "),
        "{said}"
    );
    assert!(said.contains("is running"), "{said}");

    // Or when it can't go on just before the first deletion.
    drop(r);
    let r = Rebuilds::new(false);
    r.ok();
    let whole = tree_digest(&r.game(""));
    let (out, said) = r.build("fail:clean-found");
    out.unwrap();
    assert!(tree_digest(left(&r).0.as_ref()) == whole);
    assert!(!said.contains("isn't in the new one"), "{said}");

    // Or when the game was started since the first look.
    drop(r);
    let r = Rebuilds::new(false);
    r.ok();
    let whole = tree_digest(&r.game(""));
    let (ready, launchers) = (r.tmp.path().join("ready"), r.root().join(".launchers"));
    register_as_launcher(&ready);
    let start = format!("cp -R '{}' '{}'", ready.display(), launchers.display());
    // SAFETY: env mutation under ENV_LOCK, held by `r`.
    unsafe { std::env::set_var("GOGO_TEST_RUN", start) };
    let (out, said) = r.build("run:clean-found");
    unsafe { std::env::remove_var("GOGO_TEST_RUN") };
    out.unwrap();
    assert!(tree_digest(left(&r).0.as_ref()) == whole);
    assert!(said.contains("is running"), "{said}");

    // Or just before a late change would replace a file in it.
    drop(r);
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    let (ready, launchers) = (r.tmp.path().join("ready"), r.root().join(".launchers"));
    register_as_launcher(&ready);
    r.support("cd \"$(pwd -P)\"/../game.old-*; echo late > set.ini");
    let start = format!("cp -R '{}' '{}'", ready.display(), launchers.display());
    // SAFETY: env mutation under ENV_LOCK, held by `r`.
    unsafe { std::env::set_var("GOGO_TEST_RUN", start) };
    let (out, said) = r.build("run:replacing");
    unsafe { std::env::remove_var("GOGO_TEST_RUN") };
    out.unwrap();
    assert_eq!(r.read("set.ini"), "v1");
    assert!(
        r.aside()
            .contains(&("game/set.ini".into(), "late\n".into()))
    );
    assert!(left(&r).0.contains("/game.old-") && said.contains("is running"));
}

#[test]
fn an_old_game_stays_whole_when_the_rebuild_cant_be_closed() {
    let r = Rebuilds::new(false);
    r.ok();
    let whole = tree_digest(&r.game(""));
    let (out, said) = r.build("fail:closing");
    out.unwrap();
    let (name, _) = left(&r);
    assert!(name.contains("/game.old-") && tree_digest(name.as_ref()) == whole);
    assert!(said.contains("not everything was cleaned up"), "{said}");
    assert!(said.contains("isn't in the new one"), "{said}");
}

#[test]
fn a_late_save_that_cant_be_put_aside_is_named() {
    let r = Rebuilds::new(false);
    std::fs::write(r.depot("set.ini"), "v1").unwrap();
    r.ok();
    std::fs::write(r.depot("set.ini"), "version 2").unwrap();
    let asides = r.asides();
    std::fs::create_dir_all(asides.parent().unwrap()).unwrap();
    std::fs::write(&asides, "a file where the folder has to be").unwrap();
    r.support("cd \"$(pwd -P)\"/../game.old-*; echo late > set.ini");
    let said = r.ok();
    let (name, files) = left(&r);
    assert_eq!(files[2], ("set.ini".into(), b"late\n".to_vec()));
    let first =
        "1 file of the old game's folder couldn't be brought along or put aside, such as set.ini (";
    assert!(said.contains(first), "{said}");
    assert!(
        said.contains(&format!("look for the newest version in {name}")),
        "{said}"
    );
}

#[test]
fn a_failed_rebuilds_files_go_but_what_may_be_a_save() {
    let r = Rebuilds::new(false);
    r.ok();
    std::fs::write(r.game("one.sav"), "mine").unwrap();
    std::fs::write(r.game("two.sav"), "mine").unwrap();
    let before = tree_digest(&r.game(""));
    std::fs::write(r.depot("set.ini"), "new").unwrap();
    r.support("echo played > one.sav; echo played > three.sav");
    let (out, said) = r.build("fail:support");
    out.unwrap_err();
    assert!(tree_digest(&r.game("")) == before);
    let (name, files) = left(&r);
    assert!(name.contains("/game.rest-"), "{name}");
    let names: Vec<_> = files.iter().map(|(rel, _)| &**rel).collect();
    assert_eq!(names, [RECORD, ".gogo-files.json", "one.sav", "three.sav"]);
    assert!(said.contains(&name), "{said}");
    assert!(r.aside().is_empty());
}

// — a build after a killed rebuild (#1256, #1258) —

impl Rebuilds {
    /// A played game whose next build has other files, killed at `step`.
    fn killed(step: &str) -> Rebuilds {
        let mut r = Rebuilds::new(false);
        std::fs::write(r.depot("version.txt"), "1").unwrap();
        r.ok();
        r.with_flags();
        std::fs::write(r.app().join("Contents/Resources/old"), "").unwrap();
        r.play("mine");
        std::fs::write(r.depot("version.txt"), "version 2").unwrap();
        r.build(&format!("kill:{step}")).0.unwrap_err();
        r
    }

    /// The game's folders and every app, as they are.
    fn look(&self) -> [Vec<(String, Vec<u8>)>; 2] {
        [tree_digest(&self.root()), tree_digest(&self.opts.out_dir)]
    }

    /// The old app starts on the old files only.
    fn assert_no_mix(&self, at: &str) {
        let apps = [self.app(), self.hidden("old")];
        let app = apps.iter().find(|app| app.exists()).unwrap();
        let old = app.join("Contents/Resources/old").exists();
        if self.start(app).is_ok() && old {
            assert_eq!(self.read("version.txt"), "1", "{at}");
        }
    }
}

#[test]
fn a_build_after_a_kill_leaves_another_games_app_alone() {
    // It was put where the old app goes back to, or over the new one.
    for step in ["old-app-aside", "app-in-place"] {
        let mut r = Rebuilds::killed(step);
        let theirs = r.app();
        if step == "old-app-aside" {
            copy_tree(&r.hidden("old"), &theirs);
        }
        give_away(&theirs, r.id);
        let app = tree_digest(&theirs);
        let before = r.look();
        let journal = std::fs::read(r.journal()).unwrap();
        // The build makes its app elsewhere.
        let out = r.opts.out_dir.clone();
        r.opts.out_dir = r.tmp.path().join("other");
        r.any = true;
        let (built, said) = r.build("");
        assert_eq!(tree_digest(&theirs), app, "{step}: {said}");
        if step == "old-app-aside" {
            // Where the old app would go is taken: as setup, it changes nothing.
            let e = built.unwrap_err();
            assert!(e.contains("nothing was changed"), "{e}");
            r.opts.out_dir = out;
            assert!(r.look() == before);
            assert_eq!(std::fs::read(r.journal()).unwrap(), journal);
            std::fs::rename(&theirs, r.tmp.path().join("theirs.app")).unwrap();
            r.opts.out_dir = r.tmp.path().join("other");
            r.build("").0.unwrap();
        } else {
            built.unwrap();
        }
        r.assert_settled();
        r.assert_saves(step);
    }
}

#[test]
fn a_build_after_a_kill_puts_no_planted_app_in_place() {
    for step in ["started", "copying", "old-aside", "switched", "app"] {
        // The next build is done, or fails at once.
        for next in ["", "fail:copying"] {
            let r = Rebuilds::killed(step);
            let planted = r.hidden("old");
            copy_tree(&r.app(), &planted);
            std::fs::write(planted.join("planted"), "").unwrap();
            let (out, said) = r.build(next);
            assert_eq!(out.is_ok(), next.is_empty(), "{step}: {said}");
            assert!(!r.app().join("planted").exists(), "{step}, {next}");
            assert_eq!(r.is_old(), !next.is_empty(), "{step}, {next}");
            // It is in gogo's way, so it gets another name, which is said.
            let kept = std::fs::read_dir(&r.opts.out_dir).unwrap().flatten();
            let kept = kept.map(|e| e.path()).find(|p| p.join("planted").exists());
            let kept = kept.unwrap_or_else(|| panic!("{step}, {next}: it is gone"));
            if next.is_empty() {
                let name = kept.file_name().unwrap().to_str().unwrap();
                assert!(said.contains(name), "{step}: {said}");
                r.assert_settled();
            }
            r.assert_saves(step);
        }
    }
}

#[test]
fn a_refused_build_after_a_kill_changes_nothing() {
    for step in STEPS.into_iter().filter(|s| passes(s, false)) {
        let mut r = Rebuilds::killed(step);
        let before = r.look();
        let journal = std::fs::read(r.journal()).unwrap();
        let refused = |r: &Rebuilds, why: &str| {
            let (out, said) = r.build("");
            let e = out.unwrap_err();
            assert!(e.contains(why), "{step}: {e}");
            assert!(!said.contains("starting again"), "{step}: {said}");
            assert!(r.look() == before, "{step}: {why}");
            assert_eq!(std::fs::read(r.journal()).unwrap(), journal, "{step}");
        };
        // The source is the game's own folder.
        let tree = r.opts.game_tree.replace(r.root().join("game"));
        if r.root().join("game").exists() {
            refused(&r, "this game's own folder");
        }
        r.opts.game_tree = tree;
        r.opts.overwrite = false;
        refused(&r, "already exists");
        r.opts.overwrite = true;
        // Setup still goes on, or back.
        r.set_up("").unwrap_or_else(|e| panic!("{step}: {e}"));
        r.assert_settled();
        r.assert_saves(step);
        assert_eq!(r.is_old(), !is_placed_at(step), "{step}");
        r.assert_no_mix(step);
    }
}

/// The old app starts on its own files only, also when the build after a kill stops too.
fn a_second_stop_mixes_nothing(next: &str) {
    // One of each state a kill leaves.
    for step in [
        "carried",
        "old-aside",
        "new-in-place",
        "support",
        "app",
        "old-app-aside",
        "app-in-place",
        "override-announced",
    ] {
        let at = format!("{step}, {next}");
        let r = Rebuilds::killed(step);
        r.build(next).0.unwrap_err();
        assert_eq!(r.is_old(), !is_placed_at(step), "{at}");
        r.assert_no_mix(&at);
        r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
        r.assert_no_mix(&at);
        r.assert_saves(&at);
        r.ok();
        r.assert_saves(&at);
        assert_eq!(r.read("version.txt"), "version 2", "{at}");
    }
}

#[test]
fn a_build_that_fails_after_a_kill_mixes_nothing() {
    a_second_stop_mixes_nothing("fail:copying");
}

#[test]
fn a_build_killed_after_a_kill_mixes_nothing() {
    a_second_stop_mixes_nothing("kill:started");
}

#[test]
fn a_copy_killed_after_a_kill_mixes_nothing() {
    a_second_stop_mixes_nothing("kill:copying");
}

/// The new files may have been played with a copy of the app that doesn't look for a
/// rebuild: the next build goes on from them, and neither it nor setup mixes them with the
/// old app.
#[test]
fn files_that_may_have_been_played_stay_after_a_second_stop() {
    for next in ["fail:copying", "fail:switched", "kill:carried"] {
        let r = Rebuilds::killed("old-aside");
        r.set_up("").unwrap();
        let copy = r.tmp.path().join("copy.app");
        copy_tree(&r.app(), &copy);
        unguard(&copy);
        let mark = format!("stamp=s\nbundle={}\n", copy.display());
        std::fs::write(r.root().join("portable"), mark).unwrap();
        r.build("kill:switched").0.unwrap_err();
        std::fs::write(r.game("new.dat"), "mine").unwrap();
        for _ in 0..2 {
            let (out, said) = r.build(next);
            out.unwrap_err();
            if next.starts_with("fail") {
                assert!(said.contains("the game doesn't start"), "{next}: {said}");
            }
            assert!(r.is_old() && r.game("new.dat").is_file(), "{next}");
            let said = r.start(&r.app()).unwrap_err();
            assert!(said.contains(STOPPED), "{next}: {said}");
            let e = r.set_up("").unwrap_err();
            assert!(e.contains("may have been played"), "{next}: {e}");
        }
        r.ok();
        assert!(!r.is_old() && r.game("new.dat").is_file(), "{next}");
        r.assert_saves(next);
        r.start(&r.app()).unwrap();
    }
}

/// Setup finds the way back to the first game through two stopped builds, itself killed on
/// the way; so does a third build to a whole new one.
fn two_kills_lead_back(second: &str) {
    for back in BACK.into_iter().filter(|b| *b != "back-new-app") {
        for build in [false, true] {
            let at = format!("{second}, {back}, {build}");
            let r = Rebuilds::killed("switched");
            std::fs::write(r.depot("version.txt"), "the third one").unwrap();
            r.build(&format!("kill:{second}")).0.unwrap_err();
            r.assert_no_mix(&at);
            let killed = r.set_up(&format!("kill:{back}"));
            assert_eq!(killed.unwrap_err(), "killed", "{at}");
            r.assert_no_mix(&at);
            if build {
                r.ok();
                assert!(!r.is_old(), "{at}");
                assert_eq!(r.read("version.txt"), "the third one", "{at}");
            } else {
                r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
                assert!(r.is_old(), "{at}");
                assert_eq!(r.read("version.txt"), "1", "{at}");
                r.start(&r.app()).unwrap();
                if back == "back-closed" {
                    // Only a half-made app can be left, for the next build to delete.
                    r.ok();
                }
            }
            r.assert_settled();
            r.assert_saves(&at);
        }
    }
}

#[test]
fn a_kill_in_the_recovery_leads_back() {
    two_kills_lead_back("recovering");
}

#[test]
fn a_second_kill_while_copying_leads_back() {
    two_kills_lead_back("carried");
}

#[test]
fn a_second_kill_in_the_switch_leads_back() {
    two_kills_lead_back("old-aside");
}

#[test]
fn a_second_kill_after_the_switch_leads_back() {
    two_kills_lead_back("old-app-aside");
}

/// A portable build has no journal: its old app is the one under the hidden name when
/// there is none in place.
#[test]
fn a_killed_portable_build_gets_its_old_app_back() {
    let mut r = Rebuilds::new(false);
    r.opts.portable = true;
    r.build("").0.unwrap();
    let app = tree_digest(&r.app());
    r.build("kill:old-app-aside").0.unwrap_err();
    r.opts.overwrite = false;
    let e = r.build("").0.unwrap_err();
    assert!(e.contains("already exists"), "{e}");
    assert_eq!(tree_digest(&r.hidden("old")), app);
    r.opts.overwrite = true;
    r.build("fail:started").0.unwrap_err();
    r.build("fail:app").0.unwrap_err();
    assert_eq!(tree_digest(&r.app()), app);
    // With one in place, it is somebody else's.
    let planted = r.hidden("old");
    copy_tree(&r.app(), &planted);
    give_away(&planted, r.id);
    let (out, said) = r.build("");
    out.unwrap();
    assert!(said.contains("isn't this rebuild's"), "{said}");
}

/// A game's first build had no old app to move: one of its hidden name is planted.
#[test]
fn a_build_after_a_killed_first_one_puts_no_planted_app_in_place() {
    let r = Rebuilds::new(false);
    r.build("kill:old-app-aside").0.unwrap_err();
    let planted = r.hidden("old");
    copy_tree(&r.hidden("new"), &planted);
    r.build("fail:copying").0.unwrap_err();
    assert!(planted.exists() && !r.app().exists());
    assert!(r.build("").1.contains("isn't this rebuild's"));
    assert!(r.app().is_dir());
}

/// The settling is itself killed while a planted app is there: still nobody's old app.
#[test]
fn a_kill_in_the_recovery_puts_no_planted_app_in_place() {
    for step in ["switched", "app"] {
        for build in [false, true] {
            let at = format!("{step}, {build}");
            let r = Rebuilds::killed(step);
            let planted = r.hidden("old");
            copy_tree(&r.app(), &planted);
            std::fs::write(planted.join("planted"), "").unwrap();
            r.build("kill:recovering").0.unwrap_err();
            match build {
                true => drop(r.build("fail:copying").0.unwrap_err()),
                false => drop(r.set_up("").unwrap()),
            }
            assert!(r.is_old() && planted.exists(), "{at}");
            assert!(!r.app().join("planted").exists(), "{at}");
        }
    }
}

/// No app was where this rebuild puts its own, so none was moved to the hidden name.
#[test]
fn a_planted_app_isnt_put_where_the_game_had_none() {
    for step in ["switched", "app", "old-app-aside"] {
        for build in [false, true] {
            let at = format!("{step}, {build}");
            let mut r = Rebuilds::played(false);
            let old = r.app();
            r.opts.out_dir = r.tmp.path().join("other");
            r.any = true;
            r.build(&format!("kill:{step}")).0.unwrap_err();
            let planted = r.hidden("old");
            copy_tree(&old, &planted);
            match build {
                true => drop(r.build("fail:copying").0.unwrap_err()),
                false => drop(r.set_up("").unwrap()),
            }
            assert!(!r.app().exists() && planted.exists(), "{at}");
        }
    }
}

/// A journal from before it said whether an app was moved: one of the hidden name counts
/// only where none is in place, so none is ever deleted for it.
#[test]
fn an_older_journal_never_costs_an_app() {
    let older = |step| {
        let r = Rebuilds::killed(step);
        let text = std::fs::read_to_string(r.journal()).unwrap();
        let mut journal: serde_json::Value = serde_json::from_str(&text).unwrap();
        journal.as_object_mut().unwrap().remove("moves").unwrap();
        let text = serde_json::to_string_pretty(&journal).unwrap();
        std::fs::write(r.journal(), text).unwrap();
        r
    };
    // Another game's app where the old one goes back to doesn't hide that one.
    let r = older("old-app-aside");
    copy_tree(&r.hidden("old"), &r.app());
    give_away(&r.app(), r.id);
    let before = r.look();
    let e = r.set_up("").unwrap_err();
    assert!(e.contains("nothing was changed"), "{e}");
    assert!(r.look() == before && r.journal().is_file());
    drop(r);
    for step in ["switched", "old-app-aside"] {
        for build in [false, true] {
            let at = format!("{step}, {build}");
            let r = older(step);
            if step == "switched" {
                copy_tree(&r.app(), &r.hidden("old"));
                // As if the new one's hidden dir were gone already.
                std::fs::remove_dir_all(r.hidden("new")).unwrap();
                std::fs::write(r.hidden("old").join("planted"), "").unwrap();
            }
            match build {
                true => drop(r.build("fail:copying").0.unwrap_err()),
                false => drop(r.set_up("").unwrap()),
            }
            assert!(r.is_old() && !r.app().join("planted").exists(), "{at}");
            assert_eq!(r.hidden("old").exists(), step == "switched", "{at}");
        }
    }
}

/// The disk is full when the second build has come to its app: what its undo can't say
/// must not read as a build that is done.
#[test]
fn a_full_disk_in_a_second_build_mixes_nothing() {
    for full in ["app", "old-app-aside", "app-in-place", "override"] {
        for build in [false, true] {
            let at = format!("{full}, {build}");
            let r = Rebuilds::killed("switched");
            let (out, said) = r.build(&format!("full-at:{full}"));
            out.unwrap_err();
            assert!(
                said.contains("not everything could be put back"),
                "{at}: {said}"
            );
            let setup = format!("mac-app setup {}", r.id);
            assert!(said.contains(&setup), "{at}: {said}");
            assert!(r.is_old(), "{at}");
            assert!(r.start(&r.app()).unwrap_err().contains(STOPPED), "{at}");
            if build {
                r.build("fail:copying").0.unwrap_err();
                assert!(r.start(&r.app()).unwrap_err().contains(STOPPED), "{at}");
            }
            r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
            assert!(r.is_old(), "{at}");
            assert_eq!(r.read("version.txt"), "1", "{at}");
            r.assert_saves(&at);
            r.assert_settled();
        }
    }
}

impl Rebuilds {
    /// A depot rebuild of `id` was killed once it had switched; its app is at this one's path.
    fn stopped_depot(&self, id: &str) -> std::path::PathBuf {
        let root = self.root().with_file_name(id);
        let old = "game.old-20260102T030405";
        for (dir, text) in [("game", "new"), (old, "old")] {
            std::fs::create_dir_all(root.join(dir)).unwrap();
            std::fs::write(root.join(dir).join("version.txt"), text).unwrap();
        }
        let app = self.opts.out_dir.canonicalize().unwrap();
        let journal = serde_json::json!({
            "schema": 1,
            "stage": "switched",
            "prefix": false,
            "old": old,
            "app": app.join(self.app().file_name().unwrap()),
            "had": true,
        });
        let at = macapp::rebuild::journal_path(id);
        std::fs::write(&at, serde_json::to_string_pretty(&journal).unwrap()).unwrap();
        at
    }
}

/// An installer build takes the game of the app in its place for its own until the
/// installer ran: nothing of that one's stopped rebuild is this one's.
#[test]
fn another_games_stopped_rebuild_stays_its_own() {
    for next in ["fail:copying", "fail:switched", "kill:copying"] {
        let mut r = Rebuilds::played(true);
        r.any = true;
        give_away(&r.app(), r.id);
        let theirs = r.stopped_depot("77");
        r.build(next).0.unwrap_err();
        assert!(theirs.is_file(), "{next}");
        assert_eq!(r.journal().exists(), next.starts_with("kill"), "{next}");
        if let Ok(journal) = std::fs::read_to_string(r.journal()) {
            assert!(!journal.contains("stopped"), "{next}: {journal}");
        }
    }
}

/// A build that fails before it has a journal says too that the game doesn't start.
#[test]
fn an_early_failure_after_a_kill_says_the_game_doesnt_start() {
    let r = Rebuilds::killed("switched");
    let (out, said) = r.build("fail:started");
    out.unwrap_err();
    assert!(said.contains(&format!("mac-app setup {}", r.id)), "{said}");
    drop(r);
    let mut r = Rebuilds::played(true);
    r.stopped_depot(r.id);
    let setup = r.tmp.path().join("setup_fail_inno.exe");
    std::fs::write(&setup, b"MZ").unwrap();
    r.opts.installer = Some(setup);
    let (out, said) = r.build("");
    assert!(out.unwrap_err().starts_with("installer exited 1"));
    assert!(said.contains(&format!("mac-app setup {}", r.id)), "{said}");
}

/// An installer build learns its game late, and keeps the way back of a depot build too.
#[test]
fn an_installer_build_after_a_killed_depot_one_mixes_nothing() {
    for next in ["fail:copying", "kill:copying", "kill:switched"] {
        let r = Rebuilds::played(true);
        r.stopped_depot(r.id);
        r.build(next).0.unwrap_err();
        assert!(r.is_old(), "{next}");
        assert!(r.start(&r.app()).unwrap_err().contains(STOPPED), "{next}");
        r.set_up("").unwrap_or_else(|e| panic!("{next}: {e}"));
        assert_eq!(r.read("version.txt"), "old", "{next}");
        r.assert_saves(next);
        r.assert_settled();
        r.start(&r.app()).unwrap();
    }
}

/// #1216: a real build from an offline installer has no version to compare.
#[test]
fn an_installer_games_update_is_told_in_words() {
    let r = Rebuilds::new(true);
    r.build("").0.unwrap();
    let mut app = macapp::apps::get(r.id, &r.tmp.path().join("logs"))
        .unwrap()
        .unwrap();
    app.bundle = Some(r.app());
    let downloads = r.tmp.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let way = |app: &macapp::apps::App| {
        let lines = macapp::update_hint::build_lines(app, false, &downloads);
        assert_eq!(
            lines[0],
            "newest: unknown (gogo doesn't know which version this game was built from)"
        );
        assert_eq!(lines.len(), 2);
        lines[1].clone()
    };
    let downloaded = |file: &str| {
        std::fs::write(downloads.join(file), "x").unwrap();
        let record = serde_json::json!({"product_id": 1, "file_id": file, "entry_id": "x",
            "kind": "installer", "version": "1.0", "size": 1, "path": file,
            "installed_at": "2026-01-01T00:00:00Z"});
        let record = serde_json::from_value(record).unwrap();
        let mut state = gogo::state::State::load().unwrap();
        state.update(|s| s.installs.push(record)).unwrap();
    };
    let fresh = "Building from it starts fresh: your saves stay in the old folder";
    let get = format!("update: gogo download 1 --os windows gets the current installer. {fresh}");
    assert_eq!(way(&app), get);
    // A Mac's own can't rebuild the app.
    downloaded("game_1.0.pkg");
    assert_eq!(way(&app), get);
    downloaded("setup_game_1.0.exe");
    let update =
        format!("update: gogo update 1 downloads a newer installer if there is one. {fresh}");
    assert_eq!(way(&app), update);
    app.portable = true;
    assert_eq!(
        way(&app),
        "update: no command yet: a rebuilt portable app keeps playing the old files"
    );
}

// — what a game was built from (#1268) —

const RECORD: &str = ".gogo-content.toml";

/// Builds that say, in a file of their own, what the record should.
impl Rebuilds {
    fn recorded(installer: bool) -> Rebuilds {
        let mut r = Rebuilds::new(installer);
        r.downloads = false;
        // SAFETY: env mutation under ENV_LOCK, held by `r`.
        unsafe { std::env::set_var("GOGO_DOWNLOAD_DIR", r.tmp.path()) };
        r.source("1");
        r
    }

    /// The next build's source: the language `l<version>` and one DLC from the depot, or
    /// that version from an installer.
    fn source(&self, version: &str) {
        if self.opts.installer.is_none() {
            std::fs::write(self.depot("which"), version).unwrap();
            let dlcs = [format!("7{version}")];
            let language = format!("l{version}");
            gogo::gog::depot::write_record(&self.cache(), "1", &language, &dlcs).unwrap();
            return;
        }
        let record = serde_json::json!({"product_id": 1, "file_id": "x", "entry_id": "x",
            "kind": "installer", "version": version, "size": 2, "path": "setup_test_1.0.exe",
            "installed_at": "2026-01-01T00:00:00Z"});
        let mut state = gogo::state::State::load().unwrap();
        state
            .update(|s| s.installs = vec![serde_json::from_value(record).unwrap()])
            .unwrap();
    }

    fn shown(&self) -> macapp::apps::App {
        let logs = self.tmp.path().join("logs");
        macapp::apps::get(self.id, &logs).unwrap().unwrap()
    }

    /// What the game's files are of: `None` where there are none.
    fn truth(&self) -> Option<String> {
        if self.opts.installer.is_none() {
            return std::fs::read_to_string(self.game("which")).ok();
        }
        let prefix = self.root().join("prefix");
        let old = prefix.join("drive_c/first").exists();
        prefix.is_dir().then(|| if old { "1" } else { "2" }.into())
    }

    fn assert_true(&self, at: &str) {
        let app = self.shown();
        let content = app.content.unwrap();
        let Some(truth) = self.truth() else {
            assert!(app.content_derived, "{at}");
            return;
        };
        assert!(!app.content_derived, "{at}");
        if self.opts.installer.is_some() {
            assert_eq!(content.version, Some(truth), "{at}");
        } else {
            assert_eq!(content.language, Some(format!("l{truth}")), "{at}");
            let dlc: Vec<String> = content.dlc.iter().map(|d| d.id.to_string()).collect();
            assert_eq!(dlc, [format!("7{truth}")], "{at}");
        }
    }

    /// Nothing of the record is among the player's files.
    fn assert_no_save(&self, at: &str) {
        for (name, _) in self.aside() {
            assert!(!name.contains("gogo-content"), "{at}: {name}");
        }
    }
}

/// Every way on from a rebuild that ended at each step.
fn the_record_is_of_the_files_in_place(installer: bool, way: &str) {
    let killed_twice = ["switched", "app", "app-in-place"];
    let steps = STEPS.into_iter().filter(|s| passes(s, installer));
    for step in steps.filter(|s| way != "stopped" || killed_twice.contains(s)) {
        let at = format!("{step}, {way}");
        let mut r = Rebuilds::recorded(installer);
        r.build("").0.unwrap();
        if installer {
            std::fs::write(r.root().join("prefix/drive_c/first"), "").unwrap();
        }
        r.assert_true(&at);
        // The steps of the override are only there with one to write.
        std::fs::create_dir_all(r.l4().parent().unwrap()).unwrap();
        std::fs::write(r.l4(), on_this_os("renderer = \"dxmt\"\n")).unwrap();
        r.opts.renderer = macapp::RendererChoice::Force(macapp::Renderer::Wined3d);
        r.source("2");
        let how = if way == "fail" { "fail" } else { "kill" };
        r.build(&format!("{how}:{step}")).0.unwrap_err();
        r.assert_true(&at);
        match way {
            "fail" => assert_eq!(r.truth().as_deref(), Some("1"), "{at}"),
            "setup" => {
                r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
                let new = if is_placed_at(step) { "2" } else { "1" };
                assert_eq!(r.truth().as_deref(), Some(new), "{at}");
            }
            "build" => {
                r.build("").0.unwrap();
                assert_eq!(r.truth().as_deref(), Some("2"), "{at}");
            }
            // Another build goes on from the files of the first, and is killed too.
            _ => {
                if !installer {
                    r.source("3");
                }
                r.build("kill:switched").0.unwrap_err();
                r.assert_true(&at);
                r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
            }
        }
        r.assert_true(&at);
        r.assert_no_save(&at);
        r.assert_settled();
    }
}

#[test]
fn a_depot_builds_record_is_of_the_files_in_place_after_a_failure() {
    the_record_is_of_the_files_in_place(false, "fail");
}

#[test]
fn a_depot_builds_record_is_of_the_files_in_place_after_a_kill_and_setup() {
    the_record_is_of_the_files_in_place(false, "setup");
}

#[test]
fn a_depot_builds_record_is_of_the_files_in_place_after_a_kill_and_a_build() {
    the_record_is_of_the_files_in_place(false, "build");
}

#[test]
fn a_depot_builds_record_is_of_the_files_in_place_after_two_kills() {
    the_record_is_of_the_files_in_place(false, "stopped");
}

#[test]
fn an_installer_builds_record_is_of_the_files_in_place_after_a_failure() {
    the_record_is_of_the_files_in_place(true, "fail");
}

#[test]
fn an_installer_builds_record_is_of_the_files_in_place_after_a_kill_and_setup() {
    the_record_is_of_the_files_in_place(true, "setup");
}

#[test]
fn an_installer_builds_record_is_of_the_files_in_place_after_a_kill_and_a_build() {
    the_record_is_of_the_files_in_place(true, "build");
}

#[test]
fn an_installer_builds_record_is_of_the_files_in_place_after_two_kills() {
    the_record_is_of_the_files_in_place(true, "stopped");
}

/// A game from before there were records: a way back leaves it without one.
#[test]
fn a_way_back_to_a_game_without_a_record_leaves_none() {
    for installer in [false, true] {
        let r = Rebuilds::recorded(installer);
        r.build("").0.unwrap();
        let record = |folder: &str| r.root().join(folder).join(RECORD);
        let record = record(if installer { "prefix" } else { "game" });
        std::fs::remove_file(&record).unwrap();
        let before = r.shown();
        assert!(before.content_derived);
        r.build("kill:switched").0.unwrap_err();
        assert!(record.is_file());
        r.set_up("").unwrap();
        assert!(!record.exists());
        assert_eq!(r.shown().content, before.content);
        r.build("fail:app").0.unwrap_err();
        assert!(!record.exists());
    }
}

/// The record neither keeps an old game's folder, nor counts as the player's, nor is in
/// the app, and a portable build has none.
#[test]
fn a_record_is_no_save() {
    let mut r = Rebuilds::recorded(false);
    r.build("").0.unwrap();
    std::fs::write(r.game("save.dat"), "mine").unwrap();
    // As the download left everything, the whole old folder can go.
    for version in ["2", "3"] {
        r.source(version);
        r.downloaded();
        r.build("").0.unwrap();
        assert!(!r.shown().content_derived);
        r.assert_no_save(version);
        assert_eq!(r.read("save.dat"), "mine");
    }
    assert_eq!(
        macapp::rebuild::kept(&r.root()),
        Vec::<std::path::PathBuf>::new()
    );
    let in_app = |r: &Rebuilds| r.app().join("Contents/Resources").join(RECORD).exists();
    assert!(!in_app(&r));
    r.opts.portable = true;
    r.opts.out_dir = r.tmp.path().join("portable");
    r.build("").0.unwrap();
    assert!(!in_app(&r));
}

/// After builds from both sources, the app says which files it starts.
#[test]
fn a_game_from_both_sources_has_the_record_of_the_one_it_uses() {
    let mut r = Rebuilds::recorded(false);
    r.build("").0.unwrap();
    let depot = r.app();
    let prefix = r.root().join("prefix");
    let other = gogo::gog::content::Content {
        lane: gogo::gog::content::Lane::Installer,
        version: Some("9".into()),
        ..r.shown().content.unwrap()
    };
    macapp::build_record::write(&prefix, &other).unwrap();
    r.assert_true("depot");
    // From here on the app is from an installer, with the depot's files still there.
    let toml = depot.join("Contents/Resources/gogo-launch.toml");
    let text = std::fs::read_to_string(&toml).unwrap();
    std::fs::write(
        &toml,
        text.replacen("runtime =", "lane = \"installer\"\nruntime =", 1),
    )
    .unwrap();
    assert_eq!(r.shown().content, Some(other));
    // Moved, it is the same game's; gone, nothing tells.
    let folder = r.tmp.path().join("Applications");
    std::fs::create_dir(&folder).unwrap();
    std::fs::rename(&depot, folder.join(depot.file_name().unwrap())).unwrap();
    assert!(r.shown().content_derived);
    // SAFETY: env mutation under ENV_LOCK, held by `r`.
    unsafe { std::env::set_var("GOGO_TEST_APPLICATIONS", &folder) };
    assert_eq!(r.shown().content.unwrap().version.as_deref(), Some("9"));
    unsafe { std::env::remove_var("GOGO_TEST_APPLICATIONS") };
    r.any = true;
}

/// A rebuild from the other source, there and back: the record is always that of the
/// source the app in place starts, also when setup settles a kill either way.
#[test]
fn a_change_of_source_leaves_the_record_of_the_one_in_place() {
    let mut r = Rebuilds::recorded(true);
    let root = r.tmp.path().join("home/cache/depot/1");
    let tree = root.join("Test Game");
    std::fs::create_dir_all(&tree).unwrap();
    let info = r#"{"name":"Test Game","gameId":"1","rootGameId":"1","playTasks":[{"type":"FileTask","category":"game","path":"Game.exe","isPrimary":true}]}"#;
    std::fs::write(tree.join("goggame-1.info"), info).unwrap();
    std::fs::write(tree.join("Game.exe"), "MZ").unwrap();
    gogo::gog::depot::write_record(&root, "1", "de-DE", &["7".into()]).unwrap();
    let setup = r.opts.installer.clone();
    let turn = |r: &mut Rebuilds, depot: bool| {
        r.opts.installer = setup.clone().filter(|_| !depot);
        r.opts.game_tree = depot.then(|| tree.clone());
    };
    let assert_from = |r: &Rebuilds, depot: bool, at: &str| {
        let app = r.shown();
        let c = app.content.unwrap();
        assert!(!app.content_derived, "{at}");
        let said = (
            c.lane,
            c.version.as_deref(),
            c.language.as_deref(),
            c.dlc.len(),
        );
        use gogo::gog::content::Lane;
        let of = match depot {
            true => (Lane::Depot, None, Some("de-DE"), 1),
            false => (Lane::Installer, Some("1"), None, 0),
        };
        assert_eq!(said, of, "{at}");
    };
    r.build("").0.unwrap();
    assert_from(&r, false, "first");
    for depot in [true, false] {
        for step in ["switched", "app-in-place"] {
            let at = format!("to the depot: {depot}, {step}");
            turn(&mut r, depot);
            r.build(&format!("kill:{step}")).0.unwrap_err();
            r.set_up("").unwrap_or_else(|e| panic!("{at}: {e}"));
            assert_from(&r, depot == is_placed_at(step), &at);
            r.assert_settled();
        }
    }
    for depot in [true, false] {
        turn(&mut r, depot);
        r.build("fail:switched").0.unwrap_err();
        assert_from(&r, !depot, "failed");
        r.build("").0.unwrap();
        assert_from(&r, depot, "built");
        r.assert_settled();
    }
}

/// With the download deleted, the command to update still names the language and the DLC.
#[test]
fn a_recorded_game_is_updated_without_its_download() {
    let r = Rebuilds::recorded(false);
    gogo::gog::depot::write_record(&r.cache(), "11", "de-DE", &["7".into()]).unwrap();
    r.build("").0.unwrap();
    std::fs::remove_dir_all(r.cache()).unwrap();
    let build = |id: &str, day: &str| {
        serde_json::json!({"build_id": id, "product_id": r.id, "os": "windows", "branch": null,
            "version_name": format!("v{id}"), "tags": [], "public": true,
            "date_published": format!("2026-01-{day}T00:00:00Z"), "generation": 2, "urls": []})
    };
    let list = serde_json::json!({"schema": 1, "checked": "2026-02-01T00:00:00Z",
        "totalCount": 2, "items": [build("22", "20"), build("11", "10")]});
    let windows = gog_warp::content_system::types::Platform::Windows;
    let id = r.id.parse().unwrap();
    let path = gogo::gog::builds::cache_path(&r.tmp.path().join("home/cache"), windows, id);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, list.to_string()).unwrap();
    use std::os::unix::fs::PermissionsExt as _;
    for dir in path.ancestors().skip(1).take(3) {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let lines = macapp::update_hint::build_lines(&r.shown(), false, r.tmp.path());
    let update =
        format!("update: gogo depot {id} --language de-DE --dlc 7 && gogo mac-app {id} --yes");
    assert_eq!(lines.last(), Some(&update), "{lines:?}");
}
