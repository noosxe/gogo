//! What a Mac-built game runs with and where its settings come from, for the desktop app:
//! from its files alone, with nothing run or written. The game can write some of them and
//! an app can be anyone's, so each is read with a size limit, and never through a link
//! but for the user's own override file.

use std::collections::BTreeMap;
use std::io;
use std::path::{Path, PathBuf};

use super::compat::{self, CompatEntry, EffectiveItem, Layer, Os, Sourced};
use super::error::MacAppError;
use super::launch::{GameDirs, GameState, LaunchToml};
use super::moved::{self, Located};
use super::portable::{self, Marker};
use super::{bundle, guarded, vulkan};
use crate::linuxapp::envargs::EnvSource;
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

/// One variable the game gets from its launcher.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Var {
    pub name: String,
    /// `None` for a secret.
    pub value: Option<String>,
    pub source: EnvSource,
    /// What it is set by too, without effect.
    pub beats: Vec<EnvSource>,
}

/// An app and the config in it.
struct Built {
    app: PathBuf,
    toml: LaunchToml,
}

/// How a game is set up here.
enum Found {
    /// A portable app: what it runs with was built into it.
    Portable(GameDirs, Built),
    /// By `mac-app setup`; `None` when its app isn't found, or is in two places.
    SetUp(GameDirs, Option<Built>),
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
            Some(Built { app, toml: baked })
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
        Some(baked) if baked.toml.portable.is_some() => Some(Found::Portable(dirs, baked)),
        baked => state.map(|_| Found::SetUp(dirs, baked)),
    })
}

/// The config setup applied last. One with a line break in a value is refused: the shell
/// reads it, but [`ConfValues`] goes line by line, and would take a part for the whole.
fn applied_conf(dirs: &GameDirs) -> Result<ConfValues, MacAppError> {
    let raw = guarded::read(&dirs.launch_conf)?;
    let text = String::from_utf8_lossy(&raw);
    let mut lines = text.lines().filter(|line| !line.starts_with('#'));
    if lines.any(ends_quoted) {
        return Err(unreadable("the applied config"));
    }
    Ok(ConfValues::parse(&text))
}

/// Whether `line` ends inside a single-quoted word.
fn ends_quoted(line: &str) -> bool {
    let mut quoted = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => quoted = !quoted,
            '\\' if !quoted => drop(chars.next()),
            _ => {}
        }
    }
    quoted
}

/// What the launcher of `gogid` starts it with: a portable app's own config, else the one
/// setup applied last, which the launcher keeps to until another setup succeeds. `None`
/// when the game isn't set up here, or its portable app isn't found.
pub fn runs(gogid: &str) -> Result<Option<Runs>, MacAppError> {
    let runs = match find(gogid)? {
        None => return Ok(None),
        Some(Found::Portable(_, Built { toml: baked, .. })) => Runs {
            renderer: baked.renderer,
            runtime: baked.runtime,
            args: baked.args,
        },
        Some(Found::SetUp(dirs, _)) => {
            let mut conf = applied_conf(&dirs)?;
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

/// What the launcher works a game's environment out from.
struct Inputs {
    prefix: PathBuf,
    frameworks: Option<PathBuf>,
    dlls: String,
    env: BTreeMap<String, String>,
    /// It points the game at the Vulkan driver, if there is one.
    vulkan: bool,
}

/// The variables the launcher of `gogid` starts it with, by name: like [`runs`], the ones
/// setup applied last, or those built into a portable app. What the launcher itself is
/// started with isn't known here. `None` as for [`runs`]; no secret value is returned.
pub fn env(gogid: &str) -> Result<Option<Vec<Var>>, MacAppError> {
    let vars = match find(gogid)? {
        None => return Ok(None),
        Some(Found::Portable(dirs, Built { app, toml })) => {
            let portable = toml.portable.as_ref();
            let dlls = toml.dll_overrides.iter().map(|(k, v)| format!("{k}={v}"));
            let inputs = Inputs {
                prefix: dirs.prefix,
                frameworks: portable
                    .and_then(|p| p.frameworks.as_ref())
                    .filter(|f| !f.is_empty())
                    .map(|f| app.join("Contents/Resources").join(f)),
                dlls: dlls.collect::<Vec<_>>().join(";"),
                env: toml.env,
                vulkan: portable.is_some_and(|p| p.vulkan),
            };
            exported(inputs, |_, _| (EnvSource::Baked, Vec::new()))
        }
        Some(Found::SetUp(dirs, built)) => {
            let inputs = applied(&dirs, built.as_ref())?;
            let user = user(gogid)?.env;
            let baked = built.map(|b| b.toml.env).unwrap_or_default();
            exported(inputs, |name, value| {
                let is = |env: &BTreeMap<String, String>| env.get(name).is_some_and(|v| v == value);
                if is(&user) {
                    let beats = baked.contains_key(name).then_some(EnvSource::Baked);
                    let source = EnvSource::Layer { layer: Layer::User };
                    (source, beats.into_iter().collect())
                } else if is(&baked) {
                    (EnvSource::Baked, Vec::new())
                } else {
                    // Its file has changed since setup: only the launcher still says it.
                    (EnvSource::Launcher, Vec::new())
                }
            })
        }
    };
    let texts = || {
        let vars = vars.iter();
        vars.flat_map(|v| std::iter::once(&v.name).chain(&v.value))
    };
    // A line break would be drawn as a space.
    if !fits(texts()) || texts().any(|text| text.contains(['\n', '\r'])) {
        return Err(unreadable("the game's environment"));
    }
    let hide = |var: Var| Var {
        value: var.value.filter(|_| !compat::is_secret(&var.name)),
        ..var
    };
    Ok(Some(vars.into_iter().map(hide).collect()))
}

/// What setup applied last.
fn applied(dirs: &GameDirs, built: Option<&Built>) -> Result<Inputs, MacAppError> {
    let bad = || unreadable("the applied config");
    let mut conf = applied_conf(dirs)?;
    let pairs = conf.arrays.remove("ENV").ok_or_else(bad)?;
    let pairs = pairs.iter().map(|pair| {
        let (name, value) = pair.split_once('=').ok_or_else(bad)?;
        Ok((name.to_string(), value.to_string()))
    });
    // As the launcher does with a path that isn't absolute.
    let path = |key: &str| {
        let value = conf.get(key);
        (!value.is_empty()).then(|| crate::state::data_root().join(value))
    };
    let mut vulkan = !conf.get("VULKAN").is_empty();
    // An app from before #1194 ignores the switch.
    if let Some(built) = built.filter(|_| vulkan) {
        let script = bundle::executable(&built.app).ok_or_else(|| unreadable("the app"))?;
        let script = guarded::read(&script)?;
        vulkan = String::from_utf8_lossy(&script).contains(vulkan::DRIVER_FILE);
    }
    Ok(Inputs {
        prefix: path("PREFIX").ok_or_else(bad)?,
        frameworks: path("FRAMEWORKS"),
        dlls: conf.get("DLL_OVERRIDES").to_string(),
        env: pairs.collect::<Result<_, MacAppError>>()?,
        vulkan,
    })
}

/// What the launcher exports, in its order: its own variables, the game's `env` over
/// them, then the Vulkan driver unless `env` has one. `source` says where a value of
/// `env` comes from, and what it wins over there.
fn exported(
    inputs: Inputs,
    source: impl Fn(&str, &str) -> (EnvSource, Vec<EnvSource>),
) -> Vec<Var> {
    let text = |path: &Path| path.to_string_lossy().into_owned();
    let mut own = BTreeMap::from([("WINEPREFIX", text(&inputs.prefix))]);
    if let Some(dir) = &inputs.frameworks {
        own.insert("DYLD_FALLBACK_LIBRARY_PATH", text(dir));
    }
    if !inputs.dlls.is_empty() {
        own.insert("WINEDLLOVERRIDES", inputs.dlls);
    }
    let driver = inputs.frameworks.map(|dir| dir.join(vulkan::DRIVER_FILE));
    // Those of `env` that keep the launcher's driver out, an empty one too.
    let mut chosen = Vec::new();
    if let Some(driver) = driver.filter(|d| inputs.vulkan && d.is_file()) {
        chosen.extend(["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES"]);
        chosen.retain(|name| inputs.env.contains_key(*name));
        if chosen.is_empty() {
            own.insert("VK_DRIVER_FILES", text(&driver));
            own.insert("MVK_CONFIG_LOG_LEVEL", "1".into());
        }
    }
    let mut vars: BTreeMap<String, Var> = BTreeMap::new();
    for (name, value) in inputs.env {
        let (source, mut beats) = source(&name, &value);
        let replaces = own.remove(&*name).is_some() || chosen.contains(&&*name);
        if replaces && source != EnvSource::Launcher {
            beats.push(EnvSource::Launcher);
        }
        let var = Var {
            name: name.clone(),
            value: Some(value),
            source,
            beats,
        };
        vars.insert(name, var);
    }
    for (name, value) in own {
        let var = Var {
            name: name.into(),
            value: Some(value),
            source: EnvSource::Launcher,
            beats: Vec::new(),
        };
        vars.insert(name.into(), var);
    }
    vars.into_values().collect()
}

/// The compat values of `gogid` as `gogo mac-app compat` merges them, but for a portable
/// app those it was built with: an edit since then doesn't reach it. `None` as for
/// [`runs`]. Secret `env` values are hidden.
pub fn settings(gogid: &str) -> Result<Option<Vec<Setting>>, MacAppError> {
    let items = match find(gogid)? {
        None => return Ok(None),
        Some(Found::Portable(_, Built { toml: baked, .. })) => {
            let mut entry = baked.as_compat();
            entry.vulkan = baked.portable.map(|p| p.vulkan);
            compat::merge(&[(Layer::Flags, &entry)])
                .items()
                .into_iter()
                .map(|item| setting(item, Some(BUILT_IN)))
                .collect()
        }
        Some(Found::SetUp(_, baked)) => merged(
            baked.as_ref().map(|b| &b.toml),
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

    fn env_of() -> Vec<(String, Option<String>, String)> {
        let word = |source: &EnvSource| match source {
            EnvSource::Launcher => "launcher",
            EnvSource::Baked => "built in",
            EnvSource::Layer { layer: Layer::User } => "user",
            other => panic!("{other:?}"),
        };
        let vars = env(ID).unwrap().unwrap().into_iter();
        vars.map(|v| {
            let from: Vec<_> = std::iter::once(&v.source).chain(&v.beats).collect();
            let from: Vec<_> = from.into_iter().map(word).collect();
            (v.name, v.value, from.join(" > "))
        })
        .collect()
    }

    /// One row as [`env_of`] gives it.
    fn var(name: &str, value: &str, from: &str) -> (String, Option<String>, String) {
        (name.into(), Some(value.into()), from.into())
    }

    #[test]
    fn a_variable_says_who_set_it_and_what_it_beats() {
        let home = Home::new();
        assert_eq!(env(ID).unwrap(), None);
        let map = |vars: &[(&str, &str)]| -> BTreeMap<String, String> {
            let vars = vars.iter().map(|(k, v)| (k.to_string(), v.to_string()));
            vars.collect()
        };
        let baked = home.bake(|t| t.env = map(&[("BAKED", "1"), ("BOTH", "1"), ("WAS", "1")]));
        let applied = [
            ("BAKED", "1"),
            ("BOTH", "2"),
            ("MINE", "a=b"),
            ("MY_TOKEN", "CANARY"),
            ("WAS", "2"),
            ("WINEPREFIX", "/mine"),
        ];
        home.set_up(&LaunchToml {
            env: map(&applied),
            dll_overrides: map(&[("ddraw", "n,b")]),
            ..baked
        });
        let conf = home.dir.path().join("home/games/10/launch.conf");
        let whole = std::fs::read_to_string(&conf).unwrap();
        let whole = format!("{whole}PREFIX='games/10/prefix'\n");
        std::fs::write(&conf, &whole).unwrap();
        // Changed since: what was applied is still what the game gets.
        let user = "[env]\nBOTH = \"2\"\nMINE = \"a=b\"\nMY_TOKEN = \"CANARY\"\n\
                    WAS = \"3\"\nNEW = \"1\"\nWINEPREFIX = \"/mine\"\n";
        let user = home.write("home/compat/10.toml", user);
        let mut want = vec![
            var("BAKED", "1", "built in"),
            var("BOTH", "2", "user > built in"),
            var("MINE", "a=b", "user"),
            ("MY_TOKEN".into(), None, "user".into()),
            var("WAS", "2", "launcher"),
            var("WINEDLLOVERRIDES", "ddraw=n,b", "launcher"),
            var("WINEPREFIX", "/mine", "user > launcher"),
        ];
        assert_eq!(env_of(), want);
        // Without its app, what was built in isn't known.
        let app = home.dir.path().join("away");
        std::fs::rename(home.app(), &app).unwrap();
        want[0] = var("BAKED", "1", "launcher");
        want[1] = var("BOTH", "2", "user");
        assert_eq!(env_of(), want);
        std::fs::rename(&app, home.app()).unwrap();

        // Its own file no longer says so: nobody is named, and nothing replaces itself.
        let edited = std::fs::read_to_string(&user).unwrap();
        std::fs::write(&user, edited.replace("/mine", "/other")).unwrap();
        want[0] = var("BAKED", "1", "built in");
        want[1] = var("BOTH", "2", "user > built in");
        want[6] = var("WINEPREFIX", "/mine", "launcher");
        assert_eq!(env_of(), want);

        let plain = whole.replace("'WINEPREFIX=/mine'", "");
        std::fs::write(&conf, &plain).unwrap();
        let prefix = home.dir.path().join("home/games/10/prefix");
        want[6] = var("WINEPREFIX", &prefix.to_string_lossy(), "launcher");
        assert_eq!(env_of()[6], want[6]);

        // Nothing is guessed from what can't be read, and no value is in what it says.
        let fails = || {
            let said = env(ID).unwrap_err().to_string();
            assert!(!said.contains("CANARY"), "{said}");
        };
        let long = "x".repeat(MAX_VALUE + 1);
        for bad in [
            whole.replace("ENV=(", "OTHER=("),
            format!("{whole}ENV=('CANARY')\n"),
            whole.replace("'BAKED=1'", "'BAKED=CANARY\n2'"),
            // Its first line alone would read as the whole list.
            whole.replace("'BAKED=1'", "'BAKED=it'\\''s)\nCANARY'"),
            whole.replace("ddraw=n,b", "ddraw=n\nCANARY"),
            whole.replace("'BAKED=1'", "'BAKED=1\r'"),
            format!("{whole}ENV=('A={long}')\n"),
            format!("{whole}DLL_OVERRIDES='{long}'\n"),
            format!("{whole}PREFIX=''\n"),
        ] {
            std::fs::write(&conf, bad).unwrap();
            fails();
        }
        std::fs::write(&conf, &whole).unwrap();
        std::fs::write(&user, "[env]\nMY_TOKEN = \"CANARY\n").unwrap();
        fails();
        std::fs::remove_file(user).unwrap();
        // The launcher is read only when it matters whether it knows the driver.
        let launcher = bundle::executable(&home.app()).unwrap();
        std::fs::write(&launcher, "x".repeat(guarded::MAX_CONFIG as usize + 1)).unwrap();
        env(ID).unwrap().unwrap();
        std::fs::write(&conf, format!("{whole}VULKAN='1'\n")).unwrap();
        fails();
    }

    #[test]
    fn a_portable_apps_variables_are_those_built_in() {
        let home = Home::new();
        home.bake(|t| {
            portable(t);
            t.env.insert("PLAIN".into(), "1".into());
            t.dll_overrides = [("a", "n"), ("b", "")]
                .map(|(k, v)| (k.into(), v.into()))
                .into();
            t.portable.as_mut().unwrap().frameworks = Some("fw".into());
        });
        let marker = format!("stamp=s\nbundle={}\n", home.app().display());
        home.write("home/games/10/portable", &marker);
        home.write("home/compat/10.toml", "[env]\nPLAIN = \"2\"\nNEW = \"2\"\n");
        let frameworks = home.app().join("Contents/Resources/fw");
        let driver = frameworks.join(vulkan::DRIVER_FILE);
        let prefix = home.dir.path().join("home/games/10/prefix");
        let own = |name: &str, value: &Path| var(name, &value.to_string_lossy(), "launcher");
        let mut want = vec![
            ("API_TOKEN".into(), None, "built in".into()),
            own("DYLD_FALLBACK_LIBRARY_PATH", &frameworks),
            var("PLAIN", "1", "built in"),
            var("WINEDLLOVERRIDES", "a=n;b=", "launcher"),
            own("WINEPREFIX", &prefix),
        ];
        assert_eq!(env_of(), want);
        std::fs::create_dir_all(&frameworks).unwrap();
        std::fs::write(&driver, "{}").unwrap();
        want.insert(2, var("MVK_CONFIG_LOG_LEVEL", "1", "launcher"));
        want.insert(4, own("VK_DRIVER_FILES", &driver));
        assert_eq!(env_of(), want);

        // A driver of the game's own keeps the launcher's out, and says so.
        for name in ["VK_DRIVER_FILES", "VK_ICD_FILENAMES", "VK_ADD_DRIVER_FILES"] {
            let is_there = |t: &mut LaunchToml| {
                t.env.retain(|k, _| !k.starts_with("VK_"));
                t.env.insert(name.into(), String::new());
            };
            home.bake(is_there);
            let row = |from| var(name, "", from);
            assert!(env_of().contains(&row("built in > launcher")), "{name}");
            assert!(env_of().iter().all(|v| v.0 != "MVK_CONFIG_LOG_LEVEL"));
            std::fs::rename(&driver, frameworks.join("away")).unwrap();
            assert!(env_of().contains(&row("built in")), "{name}");
            std::fs::rename(frameworks.join("away"), &driver).unwrap();
        }

        let good = home.bake(|_| {});
        let map = |k: &str, v: &str| BTreeMap::from([(k.to_string(), v.to_string())]);
        for (vars, dlls) in [
            (map("A", "x)\ny"), map("a", "n")),
            (map("A", "x\ry"), map("a", "n")),
            (map("A\nB", "1"), map("a", "n")),
            (map("A", "1"), map("a", "n\nb")),
        ] {
            home.bake(|t| (t.env, t.dll_overrides) = (vars, dlls));
            assert!(env(ID).is_err());
        }
        home.bake(|t| *t = good);
        std::fs::remove_dir_all(home.app()).unwrap();
        assert_eq!(env(ID).unwrap(), None);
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
        fails(&conf, &whole.replace("ARGS=(", "ARGS=('x)\ny' "));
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
