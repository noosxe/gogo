//! `gogo mac-app setup` settles a rebuild that was killed (#1252, design 16 §6.1): the way
//! on for a player whose game refuses to start. It needs no source files, and going back is
//! renames and deletes only. Each step leaves a state that a second run, or the next build,
//! reads right.

use super::*;
use crate::macapp::moved::Located;
use crate::macapp::setup::SetupOutcome;

/// The first [`LAUNCHER_VERSION`](launch::LAUNCHER_VERSION) that starts no game beside a
/// rebuild, or after one that was killed. With an older one, what a stopped rebuild switched
/// is never put back here.
pub const GUARDED_SINCE: u32 = 3;

/// What [`settle`] did.
#[derive(Debug, Default)]
pub(in crate::macapp) struct Settled {
    /// The setup that finished the rebuild.
    pub outcome: Option<SetupOutcome>,
    /// The old game is back.
    pub undone: bool,
    /// The app that is in place now, after an undo.
    pub app: Option<PathBuf>,
    pub said: Vec<String>,
}

/// Whether a stopped rebuild of `gogid` left more than half a copy: its game doesn't
/// start, and its saves aren't touched. The launcher asks the same of the journal.
pub fn unsettled(gogid: &str) -> bool {
    there(&journal_path(gogid))
        && !matches!(read_journal(gogid), Ok(Some(j)) if j.stage == Stage::Copying)
}

/// How to go on after a stopped rebuild, for a message.
pub fn way_on(gogid: &str) -> String {
    format!(
        "run `gogo mac-app setup {gogid}` first. It finishes the rebuild, brings the old game back, \
         or says what else to do, and deletes no saves"
    )
}

/// Refuse to put an app where a rebuild that isn't done has its own: with another one
/// there, nobody could tell how far it got.
pub(super) fn refuse_journals_app(app: &Path) -> Result<(), MacAppError> {
    for e in fs::read_dir(relocate::moves_dir())
        .into_iter()
        .flatten()
        .flatten()
    {
        let name = e.file_name().to_string_lossy().into_owned();
        let Some(id) = name.strip_suffix(".rebuild.json") else {
            continue;
        };
        if let Ok(Some(j)) = read_journal(id)
            && j.app == app
        {
            return refuse(format!(
                "a rebuild of {id} that puts its app at {} isn't finished. If none is running, {}",
                shown(app),
                way_on(id)
            ));
        }
    }
    Ok(())
}

/// Whether the launcher in `app` looks for a rebuild before it starts the game.
fn is_guarded(app: &Path) -> bool {
    bundle::executable(app)
        .and_then(|p| guarded::read(&p).ok())
        .and_then(|raw| {
            crate::linuxapp::launcher::version_of(&String::from_utf8_lossy(&raw))?
                .parse::<u32>()
                .ok()
        })
        .is_some_and(|v| v >= GUARDED_SINCE)
}

/// The old app under its hidden name, if this rebuild moved it there: it has come to the
/// apps, and there was one to move. While the old and the new one are both in place, one of
/// that name isn't the old app: a game can write there too. An older journal doesn't say
/// whether there was one: then it only counts where no app of the game is, so none is deleted.
pub(super) fn old_app(j: &Journal, gogid: &str) -> Option<PathBuf> {
    let old = hidden(&j.app, "old");
    let moved = matches!(j.stage, Stage::Switched | Stage::App)
        && j.moves.unwrap_or_else(|| !place::is_of(&j.app, gogid))
        && !(place::is_of(&j.app, gogid) && there(&hidden(&j.app, "new")));
    (moved && there(&old)).then_some(old)
}

/// An app of this game without that look: the new files may have been played with it.
fn unguarded(gogid: &str, j: &Journal) -> Option<PathBuf> {
    let mut apps = vec![j.app.clone()];
    apps.extend(old_app(j, gogid));
    apps.extend(j.stopped.as_ref().map(|stopped| stopped.app.clone()));
    let dirs = GameDirs::for_game(gogid).ok()?;
    let state = launch::GameState::load_guarded(&dirs.state_toml);
    let recorded = state.ok().flatten().map(|s| s.bundle);
    let portable = super::super::portable::marker(gogid).map(|m| m.bundle);
    for at in recorded.into_iter().chain(portable) {
        match moved::locate(&at, gogid) {
            Located::At(app) => apps.push(app),
            Located::Twice(one, other) => apps.extend([one, other]),
            Located::Nowhere => {}
        }
    }
    apps.into_iter()
        .find(|app| place::is_of(app, gogid) && !is_guarded(app))
}

/// Refuse what would stop a build from settling `j`, before it changes anything.
pub(super) fn refuse_blocked(j: &Journal, gogid: &str, dirs: &GameDirs) -> Result<(), MacAppError> {
    if let Some(old) = j.old(dirs).filter(|_| !j.prefix) {
        refuse_link(&old)?;
    }
    if j.folder.is_some() {
        refuse_linked_gog(&dirs.prefix)?;
    }
    refuse_inside(&j.app)?;
    refuse_inside(&hidden(&j.app, "old"))?;
    match j.stage == Stage::App && is_placed(&j.app) {
        true => Ok(()),
        false => refuse_taken(j, gogid),
    }
}

/// Refuse to bring the old app back where there is one that isn't this game's.
fn refuse_taken(j: &Journal, gogid: &str) -> Result<(), MacAppError> {
    if old_app(j, gogid).is_none() || !there(&j.app) || place::is_of(&j.app, gogid) {
        return Ok(());
    }
    refuse(format!(
        "a rebuild of this game stopped before it was done, and {} isn't this game's app: \
         nothing was changed. Move it to another folder, then run this again to bring the old \
         app back",
        shown(&j.app)
    ))
}

/// Settle a killed rebuild of `gogid`, under the game's lock. `bundle`: the app setup was
/// asked for. `set_up` is setup for the app it is given.
pub(in crate::macapp) fn settle(
    gogid: &str,
    bundle: Option<&Path>,
    set_up: &dyn Fn(&Path) -> Result<SetupOutcome, MacAppError>,
) -> Result<Settled, MacAppError> {
    let mut said = Vec::new();
    let done = settle_with(gogid, bundle, set_up, &mut |ev| {
        if let ProgressEvent::Warn { message } = ev {
            said.push(message.clone());
        }
    });
    match done {
        Ok(done) => Ok(Settled { said, ..done }),
        // The launcher shows the last line.
        Err(e) if said.is_empty() => Err(e),
        Err(e) => refuse(format!("{}\n{e}", said.join("\n"))),
    }
}

fn settle_with(
    gogid: &str,
    bundle: Option<&Path>,
    set_up: &dyn Fn(&Path) -> Result<SetupOutcome, MacAppError>,
    emit: Emit<'_>,
) -> Result<Settled, MacAppError> {
    let Some(j) = read_journal(gogid)? else {
        return Ok(Settled::default());
    };
    let dirs = GameDirs::for_game(gogid)?;
    let again = match j.prefix {
        true => "rebuild the game from its installer: gogo mac-app <installer.exe> --yes".into(),
        false => format!("rebuild the game: gogo mac-app {gogid} --yes"),
    };
    // What isn't there would read as moved.
    let gone = |dir: &Path, lost: &str| {
        refuse(format!(
            "a rebuild of this game stopped before it was done, and {} isn't there now: connect \
             its disk, then run this again. If it is gone for good, {lost}",
            shown(dir)
        ))
    };
    if !dirs.root.is_dir() {
        // A build doesn't go where a drive isn't mounted.
        return match launch::recorded_location(gogid) {
            Some(_) => gone(
                &dirs.root,
                &format!("run `gogo apps remove {gogid}`, then {again}"),
            ),
            None => gone(&dirs.root, &again),
        };
    }
    // Before anything moves. An older journal doesn't say whether there was a game.
    let nothing_before = j.is_first(&dirs) && j.folder.is_none() && !there(&dirs.state_toml);
    let first_stopped = || match bundle.is_some_and(Path::is_dir) {
        true => Ok(()),
        false => refuse(
            "the game's first build stopped before its app was done, so there is nothing to set \
             up yet: build the game again"
                .into(),
        ),
    };
    if j.stage == Stage::Copying {
        // Nothing of the old game has moved, and it may be running: only what the build
        // made goes. An app of the old one's hidden name isn't this build's.
        drop_aside(&j, gogid)?;
        if let Some(half) = drop_new(&j, &dirs)? {
            warn(
                emit,
                format!(
                    "the stopped rebuild's Wine prefix wasn't done and isn't used: it is kept as \
                     {}. Delete it if you don't need it",
                    shown(&half)
                ),
            );
        }
        drop_hidden_new(&j.app)?;
        remove_if_there(&journal_path(gogid))?;
        if nothing_before {
            first_stopped()?;
        }
        return Ok(Settled::default());
    }
    if let Some(dir) = j.app.parent().filter(|dir| !dir.is_dir()) {
        return gone(dir, &again);
    }
    apps::refuse_started(gogid, &dirs.root, &dirs.prefix)?;
    let played = unguarded(gogid, &j);
    let rebuild = |app: &Path| {
        format!(
            "{} doesn't look for a stopped rebuild before it starts the game, so the new files \
             may have been played and the old ones aren't put back. To go on, {again}",
            shown(app)
        )
    };
    if j.stage == Stage::App && is_placed(&j.app) {
        let at = journal_path(gogid);
        if !place::is_of(&j.app, gogid) {
            return refuse(format!(
                "a rebuild of this game stopped before it was done, and {} isn't this game's app: \
                 it was left alone. To go on, {again} --out=<another folder>",
                shown(&j.app)
            ));
        }
        if j.is_first(&dirs) {
            // Nothing to go back to: setup finishes it, now or at a start.
            finish_override(gogid, &j)?;
            remove_if_there(&at)?;
            drop_old(&j.app, emit)?;
            return Ok(Settled {
                outcome: Some(set_up(&j.app)?),
                ..Settled::default()
            });
        }
        match finish_override(gogid, &j).and_then(|()| set_up(&j.app)) {
            Ok(outcome) => {
                step("finished")?;
                if !j.prefix {
                    finish_carrying(&j, gogid, &dirs, emit)?;
                }
                remove_if_there(&at)?;
                step("finish-closed")?;
                if let Err(e) = drop_old(&j.app, emit) {
                    warn(emit, format!("the old app wasn't removed: {e}"));
                }
                // The old game stays whole: only the build that compared it knows what
                // needn't be kept.
                say_kept(&dirs, &j, emit);
                return Ok(Settled {
                    outcome: Some(outcome),
                    ..Settled::default()
                });
            }
            Err(e) => {
                let why = format!("the stopped rebuild couldn't be finished: {e}");
                if let Some(app) = played {
                    return refuse(format!("{why}\n{}", rebuild(&app)));
                }
                // Setup's own Wine processes may still be ending.
                apps::refuse_running(gogid, &dirs.root, &dirs.prefix)
                    .or_else(|e| refuse(format!("{why}\n{e}")))?;
                warn(emit, why);
                // First, so that a second look finds it not in place.
                fs::rename(&j.app, hidden(&j.app, "new"))?;
                step("back-new-app")?;
            }
        }
    } else if let Some(app) = played {
        let why = format!(
            "a rebuild of this game stopped before it was done. {}",
            rebuild(&app)
        );
        // An app without the look starts as it always did, with the setup it asks for.
        let asks = |app: PathBuf| place::is_of(&app, gogid) && !is_guarded(&app);
        if !bundle.map(launch::absolute).is_some_and(asks) {
            return refuse(why);
        }
        warn(emit, why);
        return Ok(Settled::default());
    }
    go_back(&j, gogid, &dirs, !nothing_before, emit)?;
    if nothing_before {
        first_stopped()?;
    }
    Ok(Settled {
        undone: true,
        app: Some(j.app).filter(|app| place::is_of(app, gogid)),
        ..Settled::default()
    })
}

/// Write the build's flags where it stopped before it did.
fn finish_override(gogid: &str, j: &Journal) -> Result<(), MacAppError> {
    match &j.wrote {
        Some(w) if read_override(gogid)? == w.before => {
            launch::write_atomic(&compat::user_path(gogid), &w.text)
        }
        _ => Ok(()),
    }
}

/// Bring the old game back: the installer's folder, the files, the old app, then the
/// journal goes, and last the new app. With that one gone earlier, the old app would read
/// as the new one in place. Of a build that went on from a stopped one's files, that one's
/// way back follows. `had`: there was something before the build.
fn go_back(
    j: &Journal,
    gogid: &str,
    dirs: &GameDirs,
    had: bool,
    emit: Emit<'_>,
) -> Result<(), MacAppError> {
    refuse_taken(j, gogid)?;
    // First: a build after a kill goes on from the new files and wouldn't bring it back.
    put_folder_back(j, dirs)?;
    step("back-folder")?;
    let at = j.at(dirs);
    let switched = !there(&j.made(dirs));
    if j.old.is_none() && switched && there(&at) {
        fs::rename(&at, aside(&at, "failed"))?;
    }
    // The new files stay whole, as `*.failed-<time>`: nothing of them is deleted here.
    put_back(j, dirs)?;
    step("back-files")?;
    if old_app(j, gogid).is_some() {
        put_app_back(&j.app, emit)?;
    }
    step("back-app")?;
    if !switched {
        drop_aside(j, gogid)?;
    }
    drop_new(j, dirs)?;
    setup::drop_host_drives(&dirs.prefix)?;
    if let Err(e) = restore_override(gogid, &j.wrote) {
        warn(
            emit,
            format!(
                "{} keeps what the stopped rebuild wrote: {e}",
                shown(&compat::user_path(gogid))
            ),
        );
    }
    close(j.stopped.as_deref(), gogid)?;
    step("back-closed")?;
    drop_hidden_new(&j.app)?;
    if let Some(stopped) = &j.stopped {
        return go_back(stopped, gogid, dirs, had, emit);
    }
    let prefix = match j.prefix {
        true => "",
        false => ". The Wine prefix, with the saves in it, may have new settings",
    };
    if had {
        warn(
            emit,
            format!("the stopped rebuild was undone, and what was there before it is back{prefix}"),
        );
    }
    if let Some(aside) = j.aside(gogid).filter(|dir| there(dir)) {
        let aside = shown(&aside);
        warn(
            emit,
            format!("{aside} has what that rebuild put aside: the game has your files again"),
        );
    }
    name_kept(&dirs.root, emit);
    Ok(())
}
