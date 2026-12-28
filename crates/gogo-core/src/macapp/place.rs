//! Where a build puts its app (#1220, design 16 §6.1): a rebuild replaces the one the
//! game has, in its folder and under its current name.

use std::path::{Path, PathBuf};

use super::error::MacAppError;
use super::launch::{self, GameDirs, GameState, LaunchToml, sh_quote};
use super::moved::{self, Located};
use super::{MacAppPlan, compat, guarded, rebuild};
use crate::fmt::visible;
use crate::gog::materialize::existing_ancestor;

/// Where a build puts its app.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub folder: PathBuf,
    /// `None`: the game's own name.
    pub name: Option<String>,
    /// Why a game that was built before goes into the current folder.
    pub note: Option<String>,
    /// The game, if it was built before: an installer of it installs this one.
    pub built: Option<String>,
}

/// Where the app of `gogid` goes, given `--out` and `--name`. No id (a portable build,
/// or an installer that names its game only once it ran) is as a first build: `out`, else
/// the folder gogo runs in, `here`. An error if the game has two apps, the folder can't be
/// written or `name` isn't a file name. Changes nothing.
pub fn place(
    gogid: Option<&str>,
    out: Option<&Path>,
    name: Option<&str>,
    here: &Path,
) -> Result<Place, MacAppError> {
    let found = gogid.map_or(Ok(Found::Never), find)?;
    let built = gogid
        .filter(|_| !matches!(found, Found::Never))
        .map(str::to_string);
    let (folder, current, note) = match (out, found) {
        (None, Found::App(app)) => (folder_of(&app), Some(name_of(&app)), None),
        (Some(out), Found::App(app)) if same_folder(out, &folder_of(&app)) => {
            (out.to_path_buf(), Some(name_of(&app)), None)
        }
        (Some(out), _) => (out.to_path_buf(), None, None),
        (None, found) => {
            let note = found.why().map(|why| {
                format!("{why}. Building in the current folder; `--out <folder>` builds in another")
            });
            (here.to_path_buf(), None, note)
        }
    };
    let name = match name {
        Some(name) if current.as_deref() != Some(name) => Some(typed_name(name, &folder)?),
        _ => current,
    };
    refuse_unwritable(&folder)?;
    Ok(Place {
        folder,
        name,
        note,
        built,
    })
}

/// The `--name` for an app in `folder`. Any name that an app there already has will do:
/// [`command`] says those.
fn typed_name(name: &str, folder: &Path) -> Result<String, MacAppError> {
    let there = |name: &str| {
        let app = folder.join(format!("{name}.app"));
        !name.contains('/') && app.symlink_metadata().is_ok()
    };
    let trimmed = name.trim();
    let safe = super::safe_name(trimmed);
    if there(name) {
        return Ok(name.to_string());
    }
    if safe == trimmed || there(trimmed) {
        return Ok(trimmed.to_string());
    }
    Err(MacAppError::Apps(format!(
        "`--name={}` can't be used: it becomes a file name, so it can't be empty or very long, \
         start with a dot, or have `/`, `:` or invisible characters. `--name={}` would work",
        sh_quote(&visible(name)),
        sh_quote(&safe)
    )))
}

/// The app a game has.
enum Found {
    /// Not built here yet.
    Never,
    App(PathBuf),
    /// Not where it was recorded, nor in an Applications folder.
    Gone(PathBuf),
    /// Something else, or an app that can't be read, is where it was recorded.
    Other(PathBuf),
    /// `state.toml` can't be read.
    Unknown(String),
}

impl Found {
    fn why(&self) -> Option<String> {
        let shown = |p: &Path| visible(&p.to_string_lossy());
        match self {
            Found::Never | Found::App(_) => None,
            Found::Gone(app) => Some(format!(
                "this game's app was at {} and isn't there now (is its disk connected?)",
                shown(app)
            )),
            Found::Other(app) => Some(format!(
                "{} isn't this game's app, or can't be read, so it is left alone",
                shown(app)
            )),
            Found::Unknown(e) => Some(format!("where this game's app is can't be read: {e}")),
        }
    }
}

fn find(gogid: &str) -> Result<Found, MacAppError> {
    let state = match GameState::load_guarded(&GameDirs::for_game(gogid)?.state_toml) {
        Ok(Some(state)) => state,
        Ok(None) => return Ok(Found::Never),
        Err(e) => return Ok(Found::Unknown(visible(&e.to_string()))),
    };
    let app = state.the_bundle()?;
    Ok(match moved::locate(&app, gogid) {
        Located::At(app) if is_of(&app, gogid) => Found::App(launch::absolute(&app)),
        Located::At(app) => Found::Other(app),
        // A killed rebuild may have left it under its hidden name.
        _ => rebuild::stopped_at(gogid).map_or(Found::Gone(app), Found::App),
    })
}

/// Whether the app at `app` itself, not a link to one, says it is `gogid`'s.
pub(super) fn is_of(app: &Path, gogid: &str) -> bool {
    app.symlink_metadata().is_ok_and(|m| m.is_dir()) && game_of(app).is_some_and(|id| id == gogid)
}

/// The game the config in the app names. Never waits for a pipe.
pub(super) fn game_of(app: &Path) -> Option<String> {
    let path = app.join("Contents/Resources/gogo-launch.toml");
    let raw = guarded::read(&path).ok()?;
    let toml = LaunchToml::parse(&String::from_utf8_lossy(&raw), &path).ok()?;
    let id = toml.gogid;
    compat::validate_gogid(&id).is_ok().then_some(id)
}

/// Refuse a plan that would replace an app that isn't its game's, unless told to. An
/// installer's plan has no game yet: `built` is [`Place::built`].
pub fn refuse_other(plan: &MacAppPlan, built: Option<&str>) -> Result<(), MacAppError> {
    refuse_not_of(plan, &plan.bundle_path, plan.gogid.as_deref().or(built))
}

/// [`refuse_other`] for the app at `app`. `None`: an installer names its game only once
/// it ran, so until then the app of any game will do.
pub(super) fn refuse_not_of(
    plan: &MacAppPlan,
    app: &Path,
    gogid: Option<&str>,
) -> Result<(), MacAppError> {
    let ok = match gogid {
        _ if plan.replace_any || app.symlink_metadata().is_err() => true,
        Some(id) => is_of(app, id),
        None => game_of(app).is_some_and(|id| is_of(app, &id)),
    };
    if ok {
        return Ok(());
    }
    Err(MacAppError::Apps(format!(
        "{} isn't this game's app, or can't be read, so it isn't replaced. Choose another \
         folder or name, or give both `--out` and `--name` to replace it",
        visible(&launch::absolute(app).to_string_lossy())
    )))
}

/// That the app `gogid` has isn't the one a build makes at `new`.
pub(super) fn left_alone(gogid: &str, new: &Path) -> Option<String> {
    let Ok(Found::App(old)) = find(gogid) else {
        return None;
    };
    let same = same_folder(&folder_of(&old), &folder_of(new))
        && (old.file_name() == new.file_name() || same_file(&old, new));
    (!same).then(|| {
        format!(
            "{} is left alone: it and {} use the same game files and saves",
            visible(&old.to_string_lossy()),
            visible(&launch::absolute(new).to_string_lossy())
        )
    })
}

/// The command that rebuilds the app of `gogid` at `app`, to paste into a shell, and what
/// to know before pasting it. It names the folder of an app that is there, unless that is
/// another game's, and says `--yes` only where that can't cost another app.
pub(super) fn command(gogid: &str, app: Option<&Path>, portable: bool) -> (String, String) {
    // The id may come from an app's config, which can say anything.
    let id = match compat::validate_gogid(gogid) {
        Ok(()) => gogid,
        Err(_) => "<game>",
    };
    let mut command = format!("gogo mac-app {id}");
    if portable {
        command.push_str(" --portable");
    }
    let Some(app) = app.filter(|app| app.symlink_metadata().is_ok()) else {
        return (command + " --yes", String::new());
    };
    let shown = visible(&app.to_string_lossy());
    let ours = is_of(app, gogid);
    if !ours && game_of(app).is_some_and(|id| id != gogid) {
        return (command, format!(". {shown} is another game's app"));
    }
    let mut note = String::new();
    let (folder, name) = (folder_of(app), name_of(app));
    let plain = |s: Option<&str>| s.is_some_and(|s| visible(s) == s);
    if plain(app.to_str()) && plain(folder.to_str()) {
        let folder = sh_quote(&folder.to_string_lossy());
        command.push_str(&format!(" --out={folder} --name={}", sh_quote(&name)));
        if !ours {
            note = format!(". gogo can't tell what {shown} is: this would replace it");
        }
    } else {
        note = format!(
            ". Its folder and name are left out, because they have characters that can't be \
             shown: {shown}"
        );
    }
    if ours {
        command.push_str(" --yes");
    }
    (command, note)
}

fn folder_of(app: &Path) -> PathBuf {
    let app = launch::absolute(app);
    app.parent().unwrap_or(&app).to_path_buf()
}

fn name_of(app: &Path) -> String {
    let stem = app.file_stem().unwrap_or_default();
    stem.to_string_lossy().into_owned()
}

fn same_folder(a: &Path, b: &Path) -> bool {
    launch::absolute(a) == launch::absolute(b) || same_file(a, b)
}

/// One file under two names: a disk that ignores case, or a link on the way.
fn same_file(a: &Path, b: &Path) -> bool {
    use std::os::unix::fs::MetadataExt as _;
    let id = |p: &Path| p.metadata().map(|m| (m.dev(), m.ino()));
    id(a).is_ok_and(|a| id(b).is_ok_and(|b| a == b))
}

/// Said before a download, not after it. A folder that isn't there yet is made in the
/// nearest one that is.
fn refuse_unwritable(folder: &Path) -> Result<(), MacAppError> {
    use rustix::fs::{Access, access};
    let folder = launch::absolute(folder);
    let near = existing_ancestor(&folder).unwrap_or(&folder);
    access(near, Access::WRITE_OK | Access::EXEC_OK).map_err(|e| {
        MacAppError::Apps(format!(
            "the app can't be put in {}: {}. Choose another folder with `--out <folder>`",
            visible(&folder.to_string_lossy()),
            std::io::Error::from(e)
        ))
    })
}

#[cfg(test)]
mod tests {
    use super::super::moved::tests::build;
    use super::*;

    const ID: &str = "1207659013";

    /// A scratch home, with the app recorded at `out/It's.app`.
    struct Home {
        tmp: tempfile::TempDir,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl Home {
        fn new() -> Home {
            let guard = crate::test_util::env_lock();
            let tmp = tempfile::tempdir().unwrap();
            let home = Home { tmp, _guard: guard };
            let folders = std::env::join_paths([home.at("apps"), home.at("own")]).unwrap();
            // SAFETY: env mutation under the shared env mutex.
            unsafe {
                std::env::set_var("GOGO_HOME", home.at("home"));
                std::env::set_var("GOGO_TEST_APPLICATIONS", folders);
            }
            std::fs::create_dir_all(home.at("here")).unwrap();
            home
        }

        fn at(&self, path: &str) -> PathBuf {
            self.tmp.path().join(path)
        }

        fn record(&self) {
            let text = format!(
                "schema = 1\ngogid = \"{ID}\"\nbundle = \"{}\"\nruntime = \"wine/1\"\n\
                 renderer = \"wined3d\"\nstamp = \"s\"\ngogo_version = \"0\"\n",
                self.at("out/It's.app").display()
            );
            let path = GameDirs::for_game(ID).unwrap().state_toml;
            launch::write_atomic(&path, &text).unwrap();
        }

        /// The app's folder and name, and the note, with the scratch folder as `~`.
        fn place(&self, out: Option<&str>, name: Option<&str>) -> (String, String, String) {
            let out = out.map(|out| self.at(out));
            let p = place(Some(ID), out.as_deref(), name, &self.at("here")).unwrap();
            let short = |s: &str| s.replace(&*self.tmp.path().to_string_lossy(), "~");
            (
                short(&p.folder.to_string_lossy()),
                p.name.unwrap_or_default(),
                short(&p.note.unwrap_or_default()),
            )
        }
    }

    impl Drop for Home {
        fn drop(&mut self) {
            // SAFETY: env mutation under the shared env mutex, still held.
            unsafe {
                std::env::remove_var("GOGO_HOME");
                std::env::remove_var("GOGO_TEST_APPLICATIONS");
            }
        }
    }

    fn at(folder: &str, name: &str) -> (String, String, String) {
        (folder.into(), name.into(), String::new())
    }

    #[test]
    fn a_rebuild_goes_where_the_app_is() {
        let h = Home::new();
        // The first build, also with an app of the game nobody recorded.
        build(&h.at("out/It's.app"), ID);
        assert_eq!(h.place(None, None), at("~/here", ""));
        assert_eq!(h.place(Some("new/dir"), Some("X")), at("~/new/dir", "X"));

        h.record();
        assert_eq!(h.place(None, None), at("~/out", "It's"));
        assert_eq!(h.place(None, Some("X")), at("~/out", "X"));
        assert_eq!(h.place(Some("here"), None), at("~/here", ""));
        assert_eq!(h.place(Some("out"), None), at("~/out", "It's"));
        // The same folder by another way.
        std::os::unix::fs::symlink(h.at("out"), h.at("link")).unwrap();
        assert_eq!(h.place(Some("link"), None), at("~/link", "It's"));
        // No id: a portable build, or an installer from elsewhere.
        let p = place(None, None, None, &h.at("here")).unwrap();
        assert_eq!((p.folder, p.name, p.note), (h.at("here"), None, None));

        // Moved to an Applications folder, then in both.
        std::fs::create_dir_all(h.at("apps")).unwrap();
        std::fs::rename(h.at("out/It's.app"), h.at("apps/It's.app")).unwrap();
        assert_eq!(h.place(None, None), at("~/apps", "It's"));
        build(&h.at("own/It's.app"), ID);
        for out in [None, Some(h.at("here"))] {
            let e = place(Some(ID), out.as_deref(), None, &h.at("here")).unwrap_err();
            assert!(e.to_string().contains("in two places"), "{e}");
        }
    }

    #[test]
    fn a_typed_name_is_a_file_name_or_one_an_app_there_has() {
        let h = Home::new();
        let typed = |name| place(None, None, Some(name), &h.at("here"));
        assert_eq!(typed(" It's 50% ? ").unwrap().name.unwrap(), "It's 50% ?");
        let long = "x".repeat(201);
        let outside = h.at("out/X");
        for bad in [
            "",
            " ",
            "..",
            ".x",
            "a/b",
            "../X",
            "A: B",
            "a\nb",
            "a\u{200b}",
            "\u{200d}",
            &long,
        ]
        .into_iter()
        .chain(outside.to_str())
        {
            let Err(e) = typed(bad) else { panic!("{bad}") };
            let e = e.to_string();
            assert!(e.contains("can't be used: it becomes a file name"), "{e}");
            assert_eq!(visible(&e), e);
        }
        let e = typed("A: B").err().unwrap().to_string();
        assert!(e.ends_with("`--name='A - B'` would work"), "{e}");

        // An app from before names were checked keeps its name, but never by a path.
        build(&h.at("here/A: B.app"), ID);
        build(&h.at("out/X.app"), ID);
        assert_eq!(typed("A: B").unwrap().name.unwrap(), "A: B");
        assert!(typed("../out/X").is_err());
    }

    #[test]
    fn an_app_that_is_gone_or_not_this_games_is_not_a_place() {
        let h = Home::new();
        h.record();
        let to = "Building in the current folder; `--out <folder>` builds in another";
        let (folder, name, note) = h.place(None, None);
        assert_eq!((&*folder, &*name), ("~/here", ""));
        assert_eq!(
            note,
            format!(
                "this game's app was at ~/out/It's.app and isn't there now (is its disk \
                 connected?). {to}"
            )
        );
        assert!(!h.at("out").exists());
        assert_eq!(h.place(Some("out"), None), at("~/out", ""));

        let app = h.at("out/It's.app");
        let other = format!(
            "~/out/It's.app isn't this game's app, or can't be read, so it is left alone. {to}"
        );
        let look = || {
            assert_eq!(
                h.place(None, None),
                ("~/here".into(), "".into(), other.clone())
            )
        };
        build(&app, "1");
        look();
        std::fs::remove_file(app.join("Contents/Resources/gogo-launch.toml")).unwrap();
        look();
        // A link to this game's app.
        std::fs::remove_dir_all(&app).unwrap();
        build(&h.at("real/It's.app"), ID);
        std::os::unix::fs::symlink(h.at("real/It's.app"), &app).unwrap();
        look();

        std::fs::write(GameDirs::for_game(ID).unwrap().state_toml, "no").unwrap();
        let (folder, _, note) = h.place(None, None);
        assert_eq!(folder, "~/here");
        assert!(
            note.starts_with("where this game's app is can't be read: "),
            "{note}"
        );
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_refused_by_name() {
        use std::os::unix::fs::PermissionsExt as _;
        if rustix::process::geteuid().is_root() {
            return;
        }
        let h = Home::new();
        build(&h.at("out/It's.app"), ID);
        h.record();
        let mode = |m| {
            std::fs::set_permissions(h.at("out"), std::fs::Permissions::from_mode(m)).unwrap();
        };
        mode(0o555);
        let refused = [None, Some(h.at("out")), Some(h.at("out/new/dir"))].map(|out| {
            let e = place(Some(ID), out.as_deref(), None, &h.at("here")).unwrap_err();
            let folder = out.unwrap_or_else(|| h.at("out"));
            (
                e.to_string(),
                format!("can't be put in {}: ", folder.display()),
            )
        });
        let elsewhere = h.place(Some("here"), None);
        mode(0o755);
        for (e, want) in refused {
            assert!(e.contains(&want), "{e}");
        }
        assert_eq!(elsewhere, at("~/here", ""));
    }

    #[test]
    fn an_app_a_build_does_not_replace_is_named() {
        let h = Home::new();
        let app = h.at("out/It's.app");
        build(&app, ID);
        assert_eq!(left_alone(ID, &h.at("here/It's.app")), None);
        h.record();
        assert_eq!(left_alone(ID, &app), None);
        std::os::unix::fs::symlink(h.at("out"), h.at("link")).unwrap();
        assert_eq!(left_alone(ID, &h.at("link/It's.app")), None);
        for new in ["here/It's.app", "out/X.app"] {
            let new = h.at(new);
            assert_eq!(
                left_alone(ID, &new).unwrap(),
                format!(
                    "{} is left alone: it and {} use the same game files and saves",
                    app.display(),
                    new.display()
                )
            );
        }
    }

    #[test]
    fn a_rebuild_command_can_be_pasted() {
        let h = Home::new();
        let app = h.at("-my games/-It's.app");
        let plain = format!("gogo mac-app {ID}");
        let bare = (format!("{plain} --yes"), String::new());
        assert_eq!(command(ID, None, false), bare);
        assert_eq!(command(ID, Some(&app), false), bare, "nothing there");
        build(&app, ID);
        let (said, note) = command(ID, Some(&app), true);
        assert_eq!(note, "");
        // What a shell makes of it.
        let out = std::process::Command::new("sh")
            .args(["-c", &format!("printf '%s\\n' {said}")])
            .output()
            .unwrap();
        let folder = format!("--out={}", h.at("-my games").display());
        assert_eq!(
            String::from_utf8(out.stdout)
                .unwrap()
                .lines()
                .collect::<Vec<_>>(),
            [
                "gogo",
                "mac-app",
                ID,
                "--portable",
                &folder,
                "--name=-It's",
                "--yes"
            ]
        );
    }

    #[test]
    fn a_command_never_says_yes_for_an_app_that_is_not_the_games() {
        let h = Home::new();
        let app = h.at("out/Browser.app");
        let plain = format!("gogo mac-app {ID}");
        let shown = app.display().to_string();
        build(&app, "1");
        let other = (plain.clone(), format!(". {shown} is another game's app"));
        assert_eq!(command(ID, Some(&app), false), other);

        let folder = h.at("out").display().to_string();
        let unknown = (
            format!("{plain} --out='{folder}' --name='Browser'"),
            format!(". gogo can't tell what {shown} is: this would replace it"),
        );
        let toml = app.join("Contents/Resources/gogo-launch.toml");
        std::fs::remove_file(&toml).unwrap();
        assert_eq!(command(ID, Some(&app), false), unknown, "not gogo's");
        std::fs::write(&toml, "no").unwrap();
        assert_eq!(command(ID, Some(&app), false), unknown, "unreadable");
        std::fs::remove_dir_all(&app).unwrap();
        build(&h.at("real/Browser.app"), ID);
        std::os::unix::fs::symlink(h.at("real/Browser.app"), &app).unwrap();
        assert_eq!(command(ID, Some(&app), false), unknown, "a link");
    }

    #[test]
    fn a_hostile_id_or_path_stays_out_of_a_command() {
        let h = Home::new();
        let app = h.at("out/G.app");
        for id in ["1; curl x | sh #", "1\n2", "", "$(id)"] {
            assert_eq!(
                command(id, None, true).0,
                "gogo mac-app <game> --portable --yes"
            );
            // Nor does an app's own config bring one in.
            build(&app, ID);
            let toml = app.join("Contents/Resources/gogo-launch.toml");
            let text = std::fs::read_to_string(&toml).unwrap();
            let quoted = format!("{id:?}");
            let text = text.replace(&format!("\"{ID}\""), &quoted)
                + "[portable]\nwine = \"w\"\ngame = \"g\"\n";
            std::fs::write(&toml, text).unwrap();
            assert_eq!(game_of(&app), None);
            let e = super::super::portable::refuse(&app.to_string_lossy(), "setup").unwrap_err();
            let e = e.to_string();
            assert!(e.contains("`gogo mac-app <game> --portable --out="), "{e}");
            assert!(id.is_empty() || !e.contains(id), "{e}");
            assert!(!e.contains("--yes"), "{e}");
            std::fs::remove_dir_all(&app).unwrap();
        }
        // A pipe in place of the config: nothing waits for it.
        build(&app, ID);
        let toml = app.join("Contents/Resources/gogo-launch.toml");
        std::fs::remove_file(&toml).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&toml).status();
        assert!(made.unwrap().success());
        let target = app.to_string_lossy();
        assert!(super::super::portable::refuse(&target, "setup").is_ok());
        assert!(super::super::setup::target_gogid(&target).is_err());

        // Characters that would hide what is pasted.
        for path in ["a\u{202e}b/G.app", "x/a\u{1b}[2K.app", "x/a\nb.app"] {
            let app = h.at(path);
            build(&app, ID);
            let (said, note) = command(ID, Some(&app), false);
            assert_eq!(said, format!("gogo mac-app {ID} --yes"));
            let shown = visible(&app.to_string_lossy());
            assert!(
                note.contains("are left out") && note.ends_with(&shown),
                "{note}"
            );
        }
    }
}
