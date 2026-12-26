//! What a Mac-built game runs with and where its settings come from, for the desktop app:
//! from its files alone, with nothing run or written. The game can write some of them and
//! an app can be anyone's, so each is read with a size limit, and never through a link
//! but for the user's own override file.

use std::io;
use std::path::PathBuf;

use super::compat::{self, CompatEntry, EffectiveItem, Layer, Os, Sourced};
use super::error::MacAppError;
use super::launch::{GameDirs, GameState, LaunchToml};
use super::moved::{self, Located};
use super::portable::{self, Marker};
use super::{bundle, guarded};
use crate::linuxapp::game::ConfValues;

/// More names and values in a file than this are nobody's; gogo's own are a few dozen.
const MAX_ITEMS: usize = 500;

/// The longest value, and all of a file's together: cleaning a text for display can take
/// time that grows with the square of its length.
const MAX_VALUE: usize = 4 << 10;
const MAX_VALUES: usize = 64 << 10;

/// The source of a value the app was built with, when its layer isn't recorded: a portable
/// app has them all merged, and gogo's own pick of a renderer looks like a build flag's.
pub const BUILT_IN: &str = "built into the app";

/// What a game's launcher starts it with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Runs {
    /// `<id>[/<version>]`, as gogo applied it.
    pub renderer: String,
    /// `<id>/<version>`, `path:<dir>`, or a portable app's bare version.
    pub runtime: String,
    pub args: Vec<String>,
}

/// One compat value and the layer it comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Setting {
    /// As in [`EffectiveItem::key`].
    pub key: String,
    pub words: Vec<String>,
    pub source: &'static str,
}

/// How a game is set up here.
enum Found {
    /// A portable app: what it runs with was built into it.
    Portable(LaunchToml),
    /// By `mac-app setup`; `None` when its app isn't found, or is in two places.
    SetUp(GameDirs, Option<LaunchToml>),
}

fn unreadable(what: &str) -> MacAppError {
    MacAppError::Apps(format!("{what} can't be read"))
}

/// Whether `texts` are few and short enough to be shown.
fn fits<'a>(texts: impl IntoIterator<Item = &'a String>) -> bool {
    let (mut n, mut all) = (0, 0);
    texts.into_iter().all(|text| {
        n += 1;
        all += text.len();
        n <= MAX_ITEMS && text.len() <= MAX_VALUE && all <= MAX_VALUES
    })
}

/// `entry`, just parsed, if what it sets [`fits`]. The lists come first: merging compares
/// each verb with all the others.
fn checked(entry: CompatEntry, what: &str) -> Result<CompatEntry, MacAppError> {
    let lists = [&entry.args, &entry.verbs, &entry.extra_args, &entry.wrapper];
    let fit = lists.into_iter().flatten().all(fits) && {
        let items = compat::merge(&[(Layer::User, &entry)]).items();
        fits(
            items
                .iter()
                .flat_map(|i| std::iter::once(&i.key).chain(&i.words)),
        )
    };
    fit.then_some(entry).ok_or_else(|| unreadable(what))
}

/// The app a portable launcher recorded that it ran from.
fn marked(dirs: &GameDirs) -> Result<Option<PathBuf>, MacAppError> {
    match guarded::read(&dirs.root.join(portable::MARKER)) {
        Ok(raw) => Marker::parse(&String::from_utf8_lossy(&raw))
            .map(|marker| Some(marker.bundle))
            .ok_or_else(|| unreadable("the portable app's record")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn find(gogid: &str) -> Result<Option<Found>, MacAppError> {
    compat::validate_gogid(gogid)?;
    let dirs = GameDirs::for_game(gogid)?;
    let state = GameState::load_guarded(&dirs.state_toml)?;
    let recorded = match &state {
        Some(state) => state.bundle.clone(),
        None => match marked(&dirs)? {
            Some(app) => app,
            None => return Ok(None),
        },
    };
    let baked = match moved::locate(&recorded, gogid) {
        Located::At(app) => {
            // As for Play: not another game's, and not writable by anyone.
            bundle::launcher_of(&app, gogid).ok_or_else(|| unreadable("the app"))?;
            let toml = app.join("Contents/Resources/gogo-launch.toml");
            let raw = guarded::read(&toml)?;
            let baked = LaunchToml::parse(&String::from_utf8_lossy(&raw), &toml)?;
            checked(baked.as_compat(), "the app's config")?;
            Some(baked)
        }
        Located::Twice(..) | Located::Nowhere => {
            // Built again as a portable app in the place of the one set up: what that one
            // ran with is no answer. By name, as either may have been moved since.
            let last = marked(&dirs)?;
            if last.is_some_and(|app| app.file_name() == recorded.file_name()) {
                return Ok(None);
            }
            None
        }
    };
    Ok(match baked {
        Some(baked) if baked.portable.is_some() => Some(Found::Portable(baked)),
        baked => state.map(|_| Found::SetUp(dirs, baked)),
    })
}

/// What the launcher of `gogid` starts it with: a portable app's own config, else the one
/// setup applied last, which the launcher keeps to until another setup succeeds. `None`
/// when the game isn't set up here, or its portable app isn't found.
pub fn runs(gogid: &str) -> Result<Option<Runs>, MacAppError> {
    let runs = match find(gogid)? {
        None => return Ok(None),
        Some(Found::Portable(baked)) => Runs {
            renderer: baked.renderer,
            runtime: baked.runtime,
            args: baked.args,
        },
        Some(Found::SetUp(dirs, _)) => {
            let raw = guarded::read(&dirs.launch_conf)?;
            let mut conf = ConfValues::parse(&String::from_utf8_lossy(&raw));
            Runs {
                renderer: conf.get("RENDERER").to_string(),
                runtime: conf.get("RUNTIME").to_string(),
                args: conf
                    .arrays
                    .remove("ARGS")
                    .ok_or_else(|| unreadable("the applied config"))?,
            }
        }
    };
    if runs.renderer.is_empty()
        || runs.runtime.is_empty()
        || !fits(
            [&runs.renderer, &runs.runtime]
                .into_iter()
                .chain(&runs.args),
        )
    {
        return Err(unreadable("the applied config"));
    }
    Ok(Some(runs))
}

/// The compat values of `gogid` as `gogo mac-app compat` merges them, but for a portable
/// app those it was built with: an edit since then doesn't reach it. `None` as for
/// [`runs`]. Secret `env` values are hidden.
pub fn settings(gogid: &str) -> Result<Option<Vec<Setting>>, MacAppError> {
    let items = match find(gogid)? {
        None => return Ok(None),
        Some(Found::Portable(baked)) => {
            let mut entry = baked.as_compat();
            entry.vulkan = baked.portable.map(|p| p.vulkan);
            compat::merge(&[(Layer::Flags, &entry)])
                .items()
                .into_iter()
                .map(|item| setting(item, Some(BUILT_IN)))
                .collect()
        }
        Some(Found::SetUp(_, baked)) => merged(
            baked.as_ref(),
            &compat::db_entry_for(gogid, Os::Macos).entry,
            &user(gogid)?,
        ),
    };
    if items.len() > MAX_ITEMS {
        return Err(unreadable("the compat config"));
    }
    Ok(Some(items))
}

fn setting(item: EffectiveItem, source: Option<&'static str>) -> Setting {
    Setting {
        source: source.unwrap_or(item.layer.describe()),
        key: item.key,
        words: item.words,
    }
}

/// The user's override file. It may be a link: people keep their settings elsewhere.
fn user(gogid: &str) -> Result<CompatEntry, MacAppError> {
    let raw = match guarded::read_linked(&compat::user_path(gogid), guarded::MAX_CONFIG) {
        Ok(raw) => raw,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(CompatEntry::default()),
        Err(e) => return Err(e.into()),
    };
    // The parser's reason quotes the line, which may hold a secret.
    compat::parse(&String::from_utf8_lossy(&raw), Os::Macos, Layer::User)
        .map_err(|_| unreadable("the override file"))
        .and_then(|parsed| checked(parsed.entry, "the override file"))
}

fn merged(baked: Option<&LaunchToml>, db: &CompatEntry, user: &CompatEntry) -> Vec<Setting> {
    let auto = CompatEntry {
        verbs: baked.map(|b| b.verbs.clone()),
        ..Default::default()
    };
    let mut effective =
        compat::merge(&[(Layer::Auto, &auto), (Layer::Db, db), (Layer::User, user)]);
    // The app was built with its renderer already picked, and only the user's file
    // changes it. Nothing records whether gogo or a build flag picked it.
    let mut picked = None;
    if let (Some(baked), None) = (baked, &user.renderer) {
        picked = Some(match &db.renderer {
            Some(r) if *r == baked.renderer => Layer::Db.describe(),
            _ => BUILT_IN,
        });
        effective.renderer = Some(Sourced {
            value: baked.renderer.clone(),
            layer: Layer::Auto,
        });
    }
    let items = effective.items().into_iter();
    items
        .map(|item| {
            let source = picked.filter(|_| item.key == "renderer");
            setting(item, source)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::macapp::launch::to_launch_conf;
    use crate::macapp::moved::tests::build;

    const ID: &str = "10";

    /// A made-up home with one game set up in it, and its app.
    struct Home {
        dir: tempfile::TempDir,
        _env: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Home {
            let env = crate::test_util::env_lock();
            let dir = tempfile::tempdir().unwrap();
            // SAFETY: env mutation under the shared env mutex.
            unsafe {
                std::env::set_var("GOGO_HOME", dir.path().join("home"));
                std::env::set_var(compat::DB_DIR_ENV, dir.path().join("db"));
            }
            let home = Home { dir, _env: env };
            build(&home.app(), ID);
            home
        }

        fn app(&self) -> PathBuf {
            self.dir.path().join("out/Game.app")
        }

        fn write(&self, path: &str, text: &str) -> PathBuf {
            let path = self.dir.path().join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, text).unwrap();
            path
        }

        /// Change the config in the app.
        fn bake(&self, change: impl FnOnce(&mut LaunchToml)) -> LaunchToml {
            let path = self.app().join("Contents/Resources/gogo-launch.toml");
            let raw = std::fs::read_to_string(&path).unwrap();
            let mut toml = LaunchToml::parse(&raw, &path).unwrap();
            change(&mut toml);
            std::fs::write(&path, toml.to_toml()).unwrap();
            toml
        }

        /// What setup leaves behind when it applied `applied`.
        fn set_up(&self, applied: &LaunchToml) {
            self.write("home/games/10/launch.conf", &to_launch_conf(applied, &[]));
            let state = format!(
                "schema = 1\ngogid = \"{ID}\"\nbundle = '{}'\nruntime = \"wine/1\"\n\
                 renderer = \"wined3d\"\nstamp = \"s\"\ngogo_version = \"0\"\n",
                self.app().display()
            );
            self.write("home/games/10/state.toml", &state);
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            // SAFETY: as in `new`; the lock is still held.
            unsafe {
                std::env::remove_var("GOGO_HOME");
                std::env::remove_var(compat::DB_DIR_ENV);
            }
        }
    }

    fn portable(toml: &mut LaunchToml) {
        toml.renderer = "dxmt/v0.80".into();
        toml.args = vec!["-baked".into()];
        toml.env.insert("API_TOKEN".into(), "CANARY".into());
        toml.portable = Some(crate::macapp::launch::Portable {
            wine: "wine/bin/wine".into(),
            frameworks: None,
            game: "game/G".into(),
            windows: None,
            vulkan: true,
            registry: Vec::new(),
        });
    }

    /// A compat DB entry with `renderer`.
    fn db(renderer: &str) -> String {
        format!("[platforms.macos]\nrenderer = \"{renderer}\"\nargs = [\"-db\"]\n")
    }

    fn settings_of() -> Vec<(String, String, &'static str)> {
        let all = settings(ID).unwrap().unwrap();
        all.into_iter()
            .map(|s| (s.key, s.words.join(" "), s.source))
            .collect()
    }

    fn renderer_source() -> &'static str {
        let all = settings_of().into_iter();
        all.filter(|s| s.0 == "renderer")
            .map(|s| s.2)
            .next()
            .unwrap()
    }

    #[test]
    fn a_game_runs_with_what_setup_applied_last() {
        let home = Home::new();
        assert_eq!(runs(ID).unwrap(), None);
        let applied = home.bake(|_| {});
        home.set_up(&LaunchToml {
            runtime: "wine/1+dxmt-v0.80".into(),
            renderer: "dxmt/v0.80".into(),
            args: vec!["-it's".into(), "two words".into()],
            ..applied
        });
        let want = Runs {
            renderer: "dxmt/v0.80".into(),
            runtime: "wine/1+dxmt-v0.80".into(),
            args: vec!["-it's".into(), "two words".into()],
        };
        assert_eq!(runs(ID).unwrap().as_ref(), Some(&want));
        // Asked for, but the launcher keeps to the applied config until a setup succeeds.
        home.write(
            "home/compat/10.toml",
            "renderer = \"wined3d\"\nargs = [\"-x\"]\n",
        );
        assert_eq!(runs(ID).unwrap().as_ref(), Some(&want));
        std::fs::remove_dir_all(home.app()).unwrap();
        assert_eq!(runs(ID).unwrap().as_ref(), Some(&want));
    }

    #[test]
    fn a_portable_app_says_what_was_built_into_it() {
        let home = Home::new();
        home.bake(portable);
        let marker = format!("stamp=s\nbundle={}\n", home.app().display());
        let marker = home.write("home/games/10/portable", &marker);
        home.write(
            "home/compat/10.toml",
            "renderer = \"wined3d\"\nargs = [\"-later\"]\nverbs = [\"corefonts\"]\n",
        );
        home.write("db/10.toml", &db("wined3d"));
        let found = runs(ID).unwrap().unwrap();
        assert_eq!(
            (&*found.renderer, &*found.runtime),
            ("dxmt/v0.80", "wine/1")
        );
        assert_eq!(found.args, ["-baked"]);
        let of = |key: &str, value: &str| (key.to_string(), value.to_string(), BUILT_IN);
        assert_eq!(
            settings_of(),
            [
                of("exe", r"C:\GOG\G\g.exe"),
                of("renderer", "dxmt/v0.80"),
                of("runtime", "wine/1"),
                of("env.API_TOKEN", compat::HIDDEN),
                of("args", "-baked"),
                of("vulkan", "true"),
            ]
        );

        // Built again as a portable app in the place of one gogo had set up.
        home.set_up(&home.bake(|_| {}));
        home.write("home/games/10/launch.conf", "RENDERER='old'\n");
        assert_eq!(runs(ID).unwrap().unwrap().args, ["-baked"]);

        // Not found, or in two places: what the old one ran with is no answer.
        let gone = || assert_eq!((runs(ID).unwrap(), settings(ID).unwrap()), (None, None));
        std::fs::remove_dir_all(home.app()).unwrap();
        gone();
        let folders = ["one", "two"].map(|f| home.dir.path().join(f));
        folders.iter().for_each(|f| build(&f.join("Game.app"), ID));
        let list = std::env::join_paths(&folders).unwrap();
        // SAFETY: `home` holds the shared env mutex.
        unsafe { std::env::set_var("GOGO_TEST_APPLICATIONS", list) };
        gone();
        // SAFETY: as above.
        unsafe { std::env::remove_var("GOGO_TEST_APPLICATIONS") };
        // The marker of another app says nothing of this one.
        std::fs::write(&marker, "stamp=s\nbundle=/out/Other.app\n").unwrap();
        assert!(runs(ID).is_err(), "launch.conf has no arguments");
        std::fs::remove_file(home.dir.path().join("home/games/10/state.toml")).unwrap();
        gone();
        std::fs::write(marker, "nothing").unwrap();
        assert!(runs(ID).is_err());
    }

    #[test]
    fn each_setting_names_its_layer() {
        let home = Home::new();
        home.set_up(&home.bake(|t| t.verbs = vec!["vcrun2019".into()]));
        // Picked by gogo or by a build flag: the app doesn't say.
        assert_eq!(renderer_source(), BUILT_IN);
        home.write("db/10.toml", &db("wined3d"));
        assert_eq!(renderer_source(), "L3 compat DB");
        // The app was built before this entry, or with a flag.
        home.write("db/10.toml", &db("dxmt"));
        assert_eq!(renderer_source(), BUILT_IN);

        // The user's file may be a link.
        let kept = home.write(
            "kept.toml",
            "renderer = \"dxmt\"\n[env]\nAPI_TOKEN = \"CANARY\"\nPLAIN = \"1\"\n",
        );
        let user = home.write("home/compat/10.toml", "");
        std::fs::remove_file(&user).unwrap();
        std::os::unix::fs::symlink(&kept, &user).unwrap();
        let (l1, l3, l4) = ("L1 auto", "L3 compat DB", "L4 user override");
        let want = [
            ("renderer", "dxmt", l4),
            ("verbs", "vcrun2019", l1),
            ("env.API_TOKEN", compat::HIDDEN, l4),
            ("env.PLAIN", "1", l4),
            ("args", "-db", l3),
        ]
        .map(|(key, value, source)| (key.to_string(), value.to_string(), source));
        assert_eq!(settings_of(), want);

        // Without its app, what it was built with isn't known.
        std::fs::remove_dir_all(home.app()).unwrap();
        assert!(settings_of().iter().all(|s| s.0 != "verbs"));

        std::fs::write(&kept, "[env]\nAPI_TOKEN = \"CANARY\n").unwrap();
        let said = settings(ID).unwrap_err().to_string();
        assert!(!said.contains("CANARY"), "{said}");
    }

    #[test]
    fn what_a_game_or_an_app_wrote_is_read_with_care() {
        let home = Home::new();
        let toml = home.bake(|_| {});
        home.set_up(&toml);
        let game = home.dir.path().join("home/games/10");
        let (conf, state) = (game.join("launch.conf"), game.join("state.toml"));
        let baked = home.app().join("Contents/Resources/gogo-launch.toml");
        let fails = |path: &Path, text: &str| {
            std::fs::write(path, text).unwrap();
            assert!(runs(ID).is_err(), "{path:?}: {text:.40}");
        };
        let whole = std::fs::read_to_string(&conf).unwrap();
        fails(&conf, "RENDERER='wined3d'\nRUNTIME='wine/1'\n");
        fails(&conf, "RUNTIME='wine/1'\nARGS=()\n");
        let long = "x".repeat(guarded::MAX_CONFIG as usize);
        fails(&conf, &format!("{whole}# {long}"));
        let many = "'a' ".repeat(MAX_ITEMS + 1);
        fails(&conf, &format!("{whole}ARGS=({many})\n"));
        let long = "acl=".repeat(MAX_VALUE / 4 + 1);
        for bad in [
            format!("ARGS=('{long}')"),
            format!("RUNTIME='{long}'"),
            format!("RENDERER='{long}'"),
        ] {
            fails(&conf, &format!("{whole}{bad}\n"));
        }
        let big = format!("'{}' ", &long[4..]).repeat(MAX_VALUES / MAX_VALUE + 1);
        fails(&conf, &format!("{whole}ARGS=({big})\n"));
        std::fs::write(&conf, &whole).unwrap();
        assert!(runs(ID).is_ok());

        // The same in the app, and in the override file.
        let many = || (0..=MAX_ITEMS).map(|n| n.to_string()).collect::<Vec<_>>();
        let map = || [("A".to_string(), long.clone())].into();
        let changes: [&dyn Fn(&mut LaunchToml); 7] = [
            &|t| t.renderer = long.clone(),
            &|t| t.runtime = long.clone(),
            &|t| t.args = vec![long.clone()],
            &|t| t.args = many(),
            &|t| t.verbs = many(),
            &|t| t.env = map(),
            &|t| t.dll_overrides = map(),
        ];
        for (n, change) in changes.iter().enumerate() {
            home.bake(change);
            assert!(settings(ID).is_err(), "{n}");
            std::fs::write(&baked, toml.to_toml()).unwrap();
            assert!(settings(ID).is_ok(), "{n}");
        }
        let user = home.write("home/compat/10.toml", &format!("args = [\"{long}\"]\n"));
        assert!(settings(ID).is_err());
        std::fs::write(&user, format!("verbs = {:?}\n", many())).unwrap();
        assert!(settings(ID).is_err());
        std::fs::remove_file(user).unwrap();

        // Through a link, each says the same, and is refused.
        for path in [&conf, &state, &baked] {
            let kept = home.dir.path().join("kept");
            std::fs::rename(path, &kept).unwrap();
            std::os::unix::fs::symlink(&kept, path).unwrap();
            assert!(runs(ID).is_err(), "{path:?}");
            std::fs::rename(&kept, path).unwrap();
            assert!(runs(ID).is_ok(), "{path:?}");
        }

        fails(&baked, "schema = 1\n");
        // Another game's app.
        fails(&baked, &toml.to_toml().replace("\"10\"", "\"11\""));
        assert!(settings(ID).is_err());
    }
}
