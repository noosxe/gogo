//! `gogo mac-app doctor <bundle|gogid>` (#79, docs/19 §6.6): can this game
//! work on this Mac? A list of findings (ok / warn / fail, one line each with
//! a fix hint) from read-only checks of the bundle, the runtime store, the
//! state dir, the host and the last launch. It never launches the game; the
//! only thing it changes is, with [`DoctorOptions::stop_leftovers`], Wine
//! processes a dead launcher left running in this game's prefix (#103).

use std::cell::Cell;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Output};
use std::time::Duration;

use serde::Serialize;

use crate::config::Consent;
use crate::fmt::{visible, visible_lines as lines};

use super::compat;
use super::error::MacAppError;
use super::launch::{self, GameDirs, GameState, LaunchToml};
use super::renderer::{self, Renderer, RendererRef};
use super::{bundle, catalog, d3dmetal, ddraw, guarded, installer, moved, place, store};

/// How bad a finding is. Only [`Level::Fail`] fails the command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Ok,
    /// Worth knowing, never a problem (an update is available).
    Info,
    Warn,
    Fail,
}

impl Level {
    pub fn as_str(self) -> &'static str {
        match self {
            Level::Ok => "ok",
            Level::Info => "info",
            Level::Warn => "warn",
            Level::Fail => "fail",
        }
    }
}

/// One check's answer.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Finding {
    /// The check's id: `bundle`, `codesign`, `compat`, `runtime`, `renderer`,
    /// `d3dmetal`, `stamp`, `links`, `rosetta`, `processes`, `log`.
    pub check: &'static str,
    pub level: Level,
    pub message: String,
    /// What to run or do about it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
    /// Extra lines (the last launch's output tail).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub detail: Vec<String>,
}

impl Finding {
    pub(crate) fn new(check: &'static str, level: Level, message: impl Into<String>) -> Finding {
        Finding {
            check,
            level,
            message: message.into(),
            hint: None,
            detail: vec![],
        }
    }

    pub(crate) fn ok(check: &'static str, message: impl Into<String>) -> Finding {
        Finding::new(check, Level::Ok, message)
    }

    pub(crate) fn warn(
        check: &'static str,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Finding {
        Finding::new(check, Level::Warn, message).hint(hint)
    }

    pub(crate) fn fail(
        check: &'static str,
        message: impl Into<String>,
        hint: impl Into<String>,
    ) -> Finding {
        Finding::new(check, Level::Fail, message).hint(hint)
    }

    pub(crate) fn hint(mut self, hint: impl Into<String>) -> Finding {
        self.hint = Some(hint.into());
        self
    }
}

/// The host facts the checks read; [`Host::detect`] for the real Mac, a
/// stub per field in tests.
#[derive(Debug, Clone)]
pub struct Host {
    /// `codesign`; `None`: not on this host, the check is skipped.
    pub codesign: Option<PathBuf>,
    /// The file that proves Rosetta 2 is installed; `None`: not needed here
    /// (an Intel Mac, or not macOS).
    pub rosetta: Option<PathBuf>,
    /// Where the launcher writes run logs: `<logs>/<gogid>/` (#77).
    pub logs: PathBuf,
}

impl Host {
    pub fn detect() -> Host {
        let codesign = Path::new("/usr/bin/codesign");
        let needs_rosetta = cfg!(all(target_os = "macos", target_arch = "aarch64"));
        Host {
            codesign: codesign.is_file().then(|| codesign.to_path_buf()),
            rosetta: needs_rosetta
                .then(|| PathBuf::from("/Library/Apple/usr/share/rosetta/rosetta")),
            logs: crate::state::logs_root(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct DoctorOptions {
    pub host: Host,
    /// Stop Wine processes left running in the prefix with no live launcher
    /// (the launcher's own teardown: `wineserver -k`, then SIGKILL).
    pub stop_leftovers: bool,
}

/// What [`doctor`] found.
#[derive(Debug, Clone, Serialize)]
pub struct Report {
    pub gogid: String,
    pub bundle: Option<PathBuf>,
    pub findings: Vec<Finding>,
}

impl Report {
    /// No finding failed (warnings don't count).
    pub fn ok(&self) -> bool {
        self.findings.iter().all(|f| f.level != Level::Fail)
    }
}

/// How long the programs a [`check`] starts may take.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// `codesign`, which reads the whole bundle: several GB for a portable one.
    pub codesign: Duration,
    /// `wine --version`: a runtime's first run can wait for Rosetta to translate it.
    pub wine: Duration,
}

impl Default for Limits {
    fn default() -> Limits {
        Limits {
            codesign: Duration::from_secs(120),
            wine: Duration::from_secs(30),
        }
    }
}

/// What the desktop app is told by [`check`], beyond the checks themselves.
struct How<'a> {
    host: &'a Host,
    stop_leftovers: bool,
    /// `None`: the command, which waits, and trusts the files it was pointed at.
    limits: Option<Limits>,
}

impl How<'_> {
    /// A file of the bundle or the game's dir.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        match self.limits {
            // Whatever its size, but not a pipe.
            None => guarded::read_linked(path, u64::MAX - 1),
            Some(_) => guarded::read(path),
        }
    }

    /// How to rebuild the app at `app` where it is.
    fn rebuild(&self, gogid: &str, app: &Path, portable: bool) -> String {
        self.rebuild_with(gogid, app, portable, "")
    }

    /// [`Self::rebuild`], with `flags` in the command.
    fn rebuild_with(&self, gogid: &str, app: &Path, portable: bool, flags: &str) -> String {
        let app = match self.limits {
            None => Some(app),
            // A rebuild finds the app it replaces.
            Some(_) if !portable && place::is_of(app, gogid) => None,
            Some(_) => return ask_a_terminal(gogid),
        };
        let (command, note) = place::command(gogid, app, portable);
        format!("rebuild the bundle: {command}{flags}{note}")
    }

    /// Run `cmd`, for at most what `limit` picks.
    fn run(&self, cmd: &mut Command, limit: fn(&Limits) -> Duration) -> io::Result<Output> {
        match &self.limits {
            None => cmd.output(),
            // `wine --version` ends before it looks at a prefix. It gets none anyway.
            Some(limits) => guarded::output(cmd.env_remove("WINEPREFIX"), limit(limits)),
        }
    }
}

/// `what` ran out of time: neither good nor bad.
fn not_finished(check: &'static str, what: &str, gogid: &str) -> Finding {
    Finding::warn(
        check,
        format!("not finished: {what} took too long and was stopped"),
        format!("`gogo mac-app doctor {gogid}` in a terminal waits for it"),
    )
}

/// [`doctor`] for the desktop app: nothing of the user's is stopped, `codesign` and
/// `wine --version` get a time limit, the bundle's and the game's files are read with a
/// size limit and not through links, and a bundle [`bundle::launcher_of`] would not run
/// is not looked into. No message says where the bundle is, nor quotes an override file,
/// which may hold secrets.
pub fn check(gogid: &str, host: &Host, limits: Limits) -> Result<Report, MacAppError> {
    compat::validate_gogid(gogid)?;
    let how = How {
        host,
        stop_leftovers: false,
        limits: Some(limits),
    };
    let mut report = examine(gogid, &how)?;
    if let Some(app) = &report.bundle {
        let (path, name) = (shown(app), app_name(app));
        for f in &mut report.findings {
            f.message = f.message.replace(&path, &name);
        }
    }
    Ok(report)
}

fn app_name(app: &Path) -> String {
    shown(Path::new(app.file_name().unwrap_or_default()))
}

/// `path` for a message. What a game, an app or its config chose (names, titles, versions)
/// can be any text, and goes through [`visible`] before it is in a finding.
fn shown(path: &Path) -> String {
    visible(&path.to_string_lossy())
}

/// An app [`bundle::launcher_of`] would not run.
fn cant_be_used(app: &str) -> String {
    format!(
        "{app} can't be used: a file of it is missing, broken, a link or writable by anyone, or \
         it is another game's app"
    )
}

/// Why [`check`] doesn't look into `app`, where the game's app is now or was last.
fn unusable(app: &Path, gogid: &str) -> Option<Finding> {
    match moved::locate(app, gogid) {
        moved::Located::Twice(..) => Some(Finding::fail(
            "bundle",
            format!(
                "{} is not where it was, and is in two places: this Mac's Applications folder \
                 and your own",
                app_name(app)
            ),
            "remove the one you don't use",
        )),
        moved::Located::Nowhere => Some(Finding::fail(
            "bundle",
            format!(
                "{} is not where it was, nor in an Applications folder",
                app_name(app)
            ),
            format!("put it back, or rebuild the bundle: gogo mac-app {gogid} --yes"),
        )),
        moved::Located::At(app) => bundle::launcher_of(&app, gogid).is_none().then(|| {
            Finding::fail(
                "bundle",
                cant_be_used(&app_name(&app)),
                ask_a_terminal(gogid),
            )
        }),
    }
}

/// Run every check for `target`, a gogid or a v2 bundle path. Errors only
/// when the target names no game at all; everything else is a finding.
pub fn doctor(target: &str, opts: &DoctorOptions) -> Result<Report, MacAppError> {
    let how = How {
        host: &opts.host,
        stop_leftovers: opts.stop_leftovers,
        limits: None,
    };
    examine(target, &how)
}

fn examine(target: &str, how: &How<'_>) -> Result<Report, MacAppError> {
    let given_bundle = (!is_gogid(target)).then(|| launch::absolute(Path::new(target)));
    let gogid = super::setup::target_gogid(target)?;
    let dirs = GameDirs::for_game(&gogid)?;
    let state = match how.limits {
        None => GameState::load(&dirs.state_toml),
        Some(_) => GameState::load_guarded(&dirs.state_toml),
    };
    let mut f = Vec::new();
    f.extend(check_location(&gogid, &dirs));

    // The bundle and what it baked: the one given, the one setup recorded,
    // or the portable bundle (#84) whose launcher set the prefix up.
    let bundle = given_bundle
        .or_else(|| {
            state
                .as_ref()
                .ok()
                .and_then(Option::as_ref)
                .map(GameState::bundle_now)
        })
        .or_else(|| super::portable::portable_target(&gogid));
    let refused = bundle
        .as_deref()
        .filter(|_| how.limits.is_some())
        .and_then(|b| unusable(b, &gogid));
    let toml_raw = bundle
        .as_ref()
        .map(|b| b.join("Contents/Resources/gogo-launch.toml"))
        .map(|p| how.read(&p).map(|raw| (p.clone(), raw)).map_err(|e| (p, e)));
    let baked = match &toml_raw {
        _ if refused.is_some() => {
            f.extend(refused);
            None
        }
        None => {
            f.push(Finding::fail(
                "bundle",
                format!("no state for {gogid} and no bundle given"),
                format!("pass the .app path, or build it: gogo mac-app {gogid}"),
            ));
            None
        }
        Some(Err((p, e))) => {
            f.push(Finding::fail(
                "bundle",
                format!("cannot read {}: {e}", shown(p)),
                how.rebuild(&gogid, bundle.as_deref().expect("read"), false),
            ));
            None
        }
        Some(Ok((p, raw))) => match LaunchToml::parse(&String::from_utf8_lossy(raw), p) {
            Ok(t) => {
                let app = bundle.as_deref().expect("read");
                f.push(match bundle::launcher_of(app, &gogid) {
                    Some(_) => {
                        Finding::ok("bundle", format!("{} ({})", shown(app), visible(&t.title)))
                    }
                    None => Finding::fail(
                        "bundle",
                        cant_be_used(&shown(app)),
                        match app.is_symlink() {
                            true => "put the app itself there, not a link to it".into(),
                            false => how.rebuild(&gogid, app, t.portable.is_some()),
                        },
                    ),
                });
                Some((t, raw.clone()))
            }
            Err(e) => {
                f.push(Finding::fail(
                    "bundle",
                    e.to_string(),
                    how.rebuild(&gogid, bundle.as_deref().expect("read"), false),
                ));
                None
            }
        },
    };
    if let (Some(b), Some((t, _))) = (&bundle, &baked) {
        f.push(check_codesign(how, b, &gogid, t.portable.is_some()));
    }
    if let (Some(b), Some((t, raw))) = (&bundle, &baked)
        && let Some(p) = &t.portable
    {
        portable_checks(b, t, p, raw, &dirs, &gogid, how, &mut f);
        return Ok(Report {
            gogid,
            bundle,
            findings: f,
        });
    }
    f.push(check_compat(
        &gogid,
        baked.as_ref().map(|(t, _)| t.built_from()),
    ));

    // The effective config, as setup resolves it (bundle, then L4).
    let l4_raw = std::fs::read(compat::user_path(&gogid)).ok();
    let l4 = compat::load_user(&gogid);
    if let Err(e) = &l4 {
        f.push(Finding::fail(
            "compat",
            match how.limits {
                None => e.to_string(),
                // The error quotes the line.
                Some(_) => "your override file for this game can't be read".to_string(),
            },
            format!("fix or remove {}", shown(&compat::user_path(&gogid))),
        ));
    }
    let l4_entry = l4.as_ref().map(|p| p.entry.clone()).unwrap_or_default();
    let eff = baked.as_ref().map(|(t, _)| {
        // An unknown `variant` (#85) fails setup; check the rest as if unset.
        t.effective(&compat::db_entry(&gogid).entry, &l4_entry)
            .unwrap_or_else(|reason| {
                f.push(Finding::fail(
                    "variant",
                    visible(&reason),
                    format!(
                        "fix `variant` in {} (`gogo mac-app compat {gogid}` lists them)",
                        shown(&compat::user_path(&gogid))
                    ),
                ));
                t.with_override(&l4_entry)
            })
    });
    let state = match state {
        Ok(s) => s,
        Err(e) => {
            f.push(Finding::fail(
                "stamp",
                e.to_string(),
                format!("gogo mac-app setup {gogid}"),
            ));
            None
        }
    };

    if let Some(eff) = &eff {
        let rt = check_runtime(&eff.runtime, &gogid, how, &mut f);
        let rt = rt.as_ref().map_err(|level| *level);
        let conf = how.read(&dirs.launch_conf).unwrap_or_default();
        let conf = String::from_utf8_lossy(&conf);
        check_renderer(&eff.renderer, rt, eff, &dirs, &conf, &gogid, &mut f);
        check_d3dmetal(&eff.renderer, state.as_ref(), eff, &dirs, &mut f);
    }
    if let Some((_, raw)) = &baked {
        f.push(check_stamp(
            &dirs,
            state.as_ref(),
            raw,
            l4_raw.as_deref(),
            &gogid,
        ));
    }
    f.push(check_links(&dirs, &gogid));
    f.push(check_rosetta(
        how.host,
        eff.as_ref().map(|e| e.runtime.as_str()),
    ));
    f.push(check_processes(
        &dirs,
        state.as_ref(),
        how.stop_leftovers,
        &gogid,
    ));
    f.push(how.check_log(&gogid));

    Ok(Report {
        gogid,
        bundle,
        findings: f,
    })
}

/// A portable bundle (#84) carries its runtime and renderer and sets its
/// own prefix up at launch, so the store and setup checks don't apply: the
/// bundled Wine probes, the renderer's files are in the bundle, and the
/// prefix (if there is one yet) was set up from this build of it.
#[allow(clippy::too_many_arguments)]
fn portable_checks(
    bundle: &Path,
    t: &LaunchToml,
    p: &launch::Portable,
    raw: &[u8],
    dirs: &GameDirs,
    gogid: &str,
    how: &How<'_>,
    f: &mut Vec<Finding>,
) {
    let res = bundle.join("Contents/Resources");
    let rebuild = how.rebuild(gogid, bundle, true);
    let mut compat = check_compat(gogid, Some(t.built_from()));
    compat.message.push_str(
        " (portable: the compat DB and your override were baked in at build; a change to \
         either needs a rebuild)",
    );
    f.push(compat);

    let wine = res.join(&p.wine);
    // Its config could name any program.
    let inside = || {
        let (wine, res) = (wine.canonicalize(), res.canonicalize());
        wine.is_ok_and(|w| res.is_ok_and(|r| w.starts_with(r)))
    };
    if how.limits.is_some() && wine.is_file() && !inside() {
        f.push(Finding::fail(
            "runtime",
            "the bundled Wine is not in the bundle",
            rebuild.clone(),
        ));
    } else if wine.is_file() {
        let mut cmd = Command::new(&wine);
        cmd.arg("--version");
        if let Some(fw) = &p.frameworks {
            cmd.env("DYLD_FALLBACK_LIBRARY_PATH", res.join(fw));
        }
        match how.run(&mut cmd, |l| l.wine) {
            Err(e) if e.kind() == io::ErrorKind::TimedOut => {
                f.push(not_finished(
                    "runtime",
                    "the bundled `wine --version`",
                    gogid,
                ));
            }
            Ok(out) if out.status.success() => {
                let v = String::from_utf8_lossy(&out.stdout);
                f.push(Finding::ok(
                    "runtime",
                    format!(
                        "bundled {} ({})",
                        visible(&t.runtime),
                        visible(v.lines().next().unwrap_or("").trim())
                    ),
                ));
            }
            Ok(out) => f.push(Finding::fail(
                "runtime",
                format!(
                    "the bundled Wine doesn't run (`wine --version` exited {}): {}",
                    out.status,
                    lines(String::from_utf8_lossy(&out.stderr).trim())
                ),
                rebuild.clone(),
            )),
            Err(e) => f.push(Finding::fail(
                "runtime",
                format!("cannot run the bundled Wine {}: {e}", shown(&wine)),
                rebuild.clone(),
            )),
        }
    } else {
        f.push(Finding::fail(
            "runtime",
            format!("the bundled Wine {} is missing", shown(&wine)),
            "copy the bundle again, or rebuild it",
        ));
    }

    let ddraw_dir = t.exe_dir_in(&res.join(&p.game));
    if ddraw::is_ddrawcompat(&ddraw_dir)
        && t.dll_overrides
            .get("ddraw")
            .is_some_and(|v| v.starts_with('n'))
    {
        f.push(ddrawcompat_loaded(rebuild.clone()));
    }
    match RendererRef::parse(&t.renderer).map(|r| r.renderer) {
        Ok(Renderer::Wined3d) => f.push(Finding::ok("renderer", "wined3d (built into Wine)")),
        Ok(Renderer::CncDdraw) if ddraw::has_dll(&ddraw_dir) => f.push(Finding::ok(
            "renderer",
            "cnc-ddraw: ddraw.dll in the bundled game dir",
        )),
        Ok(Renderer::CncDdraw) => f.push(Finding::fail(
            "renderer",
            "cnc-ddraw: no ddraw.dll in the bundled game dir",
            rebuild.clone(),
        )),
        Ok(Renderer::Dxmt) => {
            let overlay = Path::new(&p.wine)
                .parent()
                .and_then(Path::parent)
                .map(|e| res.join(e).join("lib/wine/x86_64-unix/winemetal.so"));
            match overlay {
                Some(o) if o.is_file() => f.push(Finding::ok(
                    "renderer",
                    "dxmt: the bundled engine has x86_64-unix/winemetal.so",
                )),
                _ => f.push(Finding::fail(
                    "renderer",
                    "dxmt: the bundled engine lacks lib/wine/x86_64-unix/winemetal.so",
                    rebuild.clone(),
                )),
            }
        }
        Ok(Renderer::D3dMetal) => f.push(Finding::fail(
            "renderer",
            "d3dmetal in a portable bundle: gogo never puts D3DMetal into one",
            how.rebuild_with(gogid, bundle, true, " --renderer dxmt"),
        )),
        // `RendererRef::parse` has only the macOS ids.
        Ok(r @ (Renderer::Dxvk | Renderer::Vkd3dProton | Renderer::D7vk)) => f.push(Finding::fail(
            "renderer",
            format!("{} is Linux only", r.id()),
            rebuild.clone(),
        )),
        Err(e) => f.push(Finding::fail("renderer", e, rebuild.clone())),
    }

    let launch_it = "launch the game: its launcher sets the prefix up".to_string();
    f.push(if !dirs.prefix.is_dir() {
        Finding::ok(
            "stamp",
            "no prefix yet: the first launch creates it with the bundled Wine",
        )
    } else {
        match super::portable::marker(gogid) {
            Some(m) if m.stamp == launch::stamp(raw, None) => {
                Finding::ok("stamp", "prefix set up from this bundle")
            }
            Some(m) => Finding::warn(
                "stamp",
                format!(
                    "prefix set up from another build of this game ({}): the next launch \
                     applies this one's verbs and registry values",
                    shown(&m.bundle)
                ),
                launch_it,
            ),
            None => Finding::warn(
                "stamp",
                "the prefix exists, but this bundle never set it up (a gogo install of the \
                 same game, or a first launch that didn't finish): the next launch applies \
                 its verbs and registry values",
                launch_it,
            ),
        }
    });
    f.push(check_links(dirs, gogid));
    f.push(check_rosetta(how.host, None));
    f.push(check_processes(dirs, None, how.stop_leftovers, gogid));
    f.push(how.check_log(gogid));
}

fn is_gogid(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

/// For the desktop app, whose lines say no folder, where the command needs one.
fn ask_a_terminal(gogid: &str) -> String {
    format!("`gogo mac-app doctor {gogid}` in a terminal says how to rebuild it")
}

// — the checks —

fn check_codesign(how: &How<'_>, bundle: &Path, gogid: &str, portable: bool) -> Finding {
    let Some(codesign) = &how.host.codesign else {
        return Finding::ok("codesign", "skipped: no codesign on this host");
    };
    let mut cmd = Command::new(codesign);
    cmd.args(["--verify", "--deep", "--strict"]).arg(bundle);
    match how.run(&mut cmd, |l| l.codesign) {
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            not_finished("codesign", "`codesign --verify`", gogid)
        }
        Ok(out) if out.status.success() => Finding::ok("codesign", "signature valid"),
        Ok(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            let last = err.lines().rfind(|l| !l.trim().is_empty()).unwrap_or("");
            Finding::fail(
                "codesign",
                format!("codesign --verify failed: {}", visible(last.trim())),
                how.rebuild(gogid, bundle, portable),
            )
        }
        Err(e) => Finding::warn(
            "codesign",
            format!("could not run {}: {e}", shown(codesign)),
            "check the Xcode command line tools",
        ),
    }
}

/// The compat status for the lane the bundle was built from (#56); `None`
/// (no readable bundle) = whatever lane the entry was seen on.
fn check_compat(gogid: &str, lane: Option<compat::Lane>) -> Finding {
    let (eff, _) = compat::db_and_user(gogid);
    let line = lines(&eff.status_line_for(lane));
    match eff.status_for(lane) {
        compat::Status::Broken => Finding::warn(
            "compat",
            line,
            format!("see `gogo mac-app compat {gogid}`; it may not run at all"),
        ),
        _ => Finding::ok("compat", line),
    }
}

/// The effective runtime is resolvable and probes; a `path:` one (a host
/// Wine, #125) works but warns. Without one, how bad it is that what needs it
/// can't be checked: that a runtime is broken is said once.
fn check_runtime(
    r: &str,
    gogid: &str,
    how: &How<'_>,
    f: &mut Vec<Finding>,
) -> Result<super::runtime::Runtime, Level> {
    let late = Cell::new(false);
    let run = |cmd: &mut Command| {
        how.run(cmd, |l| l.wine)
            .inspect_err(|e| late.set(e.kind() == io::ErrorKind::TimedOut))
    };
    let found = launch::resolve_ref_by(r, &run);
    let r = &*visible(r);
    match found {
        Err(_) if late.get() => {
            f.push(not_finished(
                "runtime",
                &format!("`wine --version` of {r}"),
                gogid,
            ));
            Err(Level::Warn)
        }
        Ok(rt) if r.starts_with("path:") => {
            f.push(Finding::warn(
                "runtime",
                format!(
                    "{r} is a host Wine outside the store ({}): not pinned, no renderer \
                     overlays, can change under the game",
                    visible(&rt.version)
                ),
                format!("gogo mac-app --retarget {gogid} --runtime winecx"),
            ));
            Ok(rt)
        }
        Ok(rt) => {
            f.push(Finding::ok(
                "runtime",
                format!("{r} ({})", visible(&rt.version)),
            ));
            Ok(rt)
        }
        Err(e) => {
            let hint = match r.strip_prefix("path:") {
                Some(_) => format!(
                    "reinstall that Wine, or gogo mac-app --retarget {gogid} --runtime winecx"
                ),
                None => catalog::install_command(r)
                    .unwrap_or_else(|| format!("gogo mac-app --retarget {gogid} --runtime winecx")),
            };
            f.push(Finding::fail(
                "runtime",
                format!("{r}: {}", visible(&e.to_string())),
                hint,
            ));
            Err(Level::Ok)
        }
    }
}

/// The game's DDrawCompat with an override that loads it (#199).
fn ddrawcompat_loaded(fix: String) -> Finding {
    Finding::fail(
        "renderer",
        "ddraw=n,b loads the game's DDrawCompat beside the exe, which doesn't run under Wine: \
         the game exits at once",
        fix,
    )
}

/// The files the chosen renderer needs: a derived runtime with the overlay
/// (DXMT, D3DMetal), or `ddraw.dll` beside the exe (cnc-ddraw).
fn check_renderer(
    r: &str,
    rt: Result<&super::runtime::Runtime, Level>,
    eff: &LaunchToml,
    dirs: &GameDirs,
    launch_conf: &str,
    gogid: &str,
    f: &mut Vec<Finding>,
) {
    let setup = format!("gogo mac-app setup {gogid}");
    let ddraw_dir = eff
        .tree_name()
        .map(|n| eff.exe_dir_in(&dirs.prefix.join("drive_c/GOG").join(n)));
    if ddraw_dir.as_deref().is_some_and(ddraw::is_ddrawcompat)
        && (eff
            .dll_overrides
            .get("ddraw")
            .is_some_and(|v| v.starts_with('n'))
            || launch_conf.contains("ddraw=n"))
    {
        f.push(ddrawcompat_loaded(format!(
            "drop ddraw from dll_overrides in {}, then {setup}",
            shown(&compat::user_path(gogid))
        )));
    }
    let rref = match RendererRef::parse(r) {
        Ok(rref) => rref,
        Err(e) => {
            f.push(Finding::fail(
                "renderer",
                e,
                format!("fix `renderer` in {}", shown(&compat::user_path(gogid))),
            ));
            return;
        }
    };
    match rref.renderer {
        Renderer::Wined3d => f.push(Finding::ok("renderer", "wined3d (built into Wine)")),
        Renderer::CncDdraw => match ddraw_dir {
            Some(d) if ddraw::has_dll(&d) => f.push(Finding::ok(
                "renderer",
                "cnc-ddraw: ddraw.dll in the game dir",
            )),
            _ => f.push(Finding::fail(
                "renderer",
                "cnc-ddraw: no ddraw.dll in the game dir",
                setup,
            )),
        },
        // `RendererRef::parse` has only the macOS ids.
        Renderer::Dxvk | Renderer::Vkd3dProton | Renderer::D7vk => f.push(Finding::fail(
            "renderer",
            format!("{} is Linux only", rref.renderer.id()),
            format!("fix `renderer` in {}", shown(&compat::user_path(gogid))),
        )),
        Renderer::D3dMetal if !renderer::d3dmetal_available() => f.push(Finding::ok(
            "renderer",
            "d3dmetal without consent: setup runs wined3d instead (see d3dmetal)",
        )),
        Renderer::Dxmt | Renderer::D3dMetal => {
            let name = rref.renderer.name();
            let rt = match rt {
                Ok(rt) => rt,
                Err(level) => {
                    f.push(Finding::new(
                        "renderer",
                        level,
                        format!("{name}: not checked (no runtime)"),
                    ));
                    return;
                }
            };
            if !rt.is_crossover() {
                f.push(Finding::fail(
                    "renderer",
                    format!(
                        "{name} needs a CrossOver-source engine (winecx), not {}",
                        visible(&rt.version)
                    ),
                    format!("gogo mac-app --retarget {gogid} --runtime winecx"),
                ));
                return;
            }
            let id = rref.renderer.id();
            let ver = rref.version_here();
            let Some((payload, _)) = store::installed(id, ver.as_deref()) else {
                f.push(Finding::fail(
                    "renderer",
                    format!(
                        "{id}/{} is not in the renderer store",
                        visible(&ver.unwrap_or_default())
                    ),
                    // Setup can't fetch a version that isn't the pin.
                    match rref.pin_instead() {
                        Some(_) => format!("gogo mac-app --retarget {gogid} --renderer {id}"),
                        None => setup,
                    },
                ));
                return;
            };
            let base = launch::runtime_ref(rt);
            let Some((base_id, base_ver)) =
                base.split_once('/').filter(|_| !base.starts_with("path:"))
            else {
                f.push(Finding::fail(
                    "renderer",
                    format!("{name}: runtime {} is outside the store", visible(&base)),
                    format!("gogo mac-app --retarget {gogid} --runtime winecx"),
                ));
                return;
            };
            let dv = store::derived_version(base_ver, &payload);
            let derived = format!("{base_id}/{dv}");
            let Some((m, root)) = store::installed(base_id, Some(&dv)) else {
                f.push(Finding::fail(
                    "renderer",
                    format!("derived runtime {derived} is not in the store"),
                    setup,
                ));
                return;
            };
            // The payload's `<arch>-unix/<file>` (`x86_64-unix/winemetal.so`),
            // overlaid into the derived engine's `lib/wine/`.
            let rel: PathBuf = Path::new(&payload.entry_rel)
                .components()
                .rev()
                .take(2)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            let engine = root
                .join(&m.entry_rel)
                .parent()
                .and_then(Path::parent)
                .map(Path::to_path_buf)
                .unwrap_or_else(|| root.join("engine"));
            let file = engine.join("lib/wine").join(&rel);
            if file.is_file() {
                f.push(Finding::ok(
                    "renderer",
                    format!("{name}: {derived} has {}", shown(&rel)),
                ));
            } else {
                f.push(Finding::fail(
                    "renderer",
                    format!("{name}: {derived} lacks lib/wine/{}", shown(&rel)),
                    format!("gogo runtimes prune {derived}, then {setup}"),
                ));
            }
        }
    }
}

/// D3DMetal consent (#71), only when D3DMetal is the renderer or the one
/// "Try next renderer" would switch to.
fn check_d3dmetal(
    r: &str,
    state: Option<&GameState>,
    eff: &LaunchToml,
    dirs: &GameDirs,
    f: &mut Vec<Finding>,
) {
    let current = RendererRef::parse(r).is_ok_and(|r| r.renderer == Renderer::D3dMetal);
    let next = || {
        let game = eff
            .tree_name()
            .map(|n| dirs.prefix.join("drive_c/GOG").join(n))
            .filter(|g| g.is_dir())?;
        let exe = launch::windows_to_unix(&dirs.prefix, &eff.exe).filter(|e| e.is_file());
        let pick = renderer::auto(&game, exe.as_deref());
        let applied = state.map_or(r, |s| s.renderer.as_str());
        (renderer::next_after(&pick, applied, true) == Some(Renderer::D3dMetal)).then_some(())
    };
    if !current && next().is_none() {
        return;
    }
    let role = if current {
        "the renderer"
    } else {
        "the next renderer"
    };
    let hint = format!(
        "to allow it, set {} = \"yes\" in {}",
        d3dmetal::KEY,
        shown(&d3dmetal::config_path())
    );
    f.push(match d3dmetal::stored() {
        Some(Consent::Yes) => {
            Finding::ok("d3dmetal", format!("D3DMetal is {role}; download allowed"))
        }
        Some(Consent::No) => Finding::warn(
            "d3dmetal",
            format!("D3DMetal is {role}, but you declined its download: wined3d runs instead"),
            hint,
        ),
        None => Finding::warn(
            "d3dmetal",
            format!(
                "D3DMetal is {role}, but you were never asked to allow it: wined3d runs instead"
            ),
            hint,
        ),
    });
}

/// Prefix present, and setup's stamp matches the bundle TOML + L4 file.
fn check_stamp(
    dirs: &GameDirs,
    state: Option<&GameState>,
    toml_raw: &[u8],
    l4_raw: Option<&[u8]>,
    gogid: &str,
) -> Finding {
    let setup = format!("gogo mac-app setup {gogid}");
    if !dirs.prefix.is_dir() {
        return Finding::fail(
            "stamp",
            format!("no prefix at {}", shown(&dirs.prefix)),
            setup,
        );
    }
    let Some(state) = state.filter(|_| dirs.launch_conf.is_file()) else {
        return Finding::fail(
            "stamp",
            "setup never completed (no state.toml or launch.conf)",
            setup,
        );
    };
    let want = launch::stamp(toml_raw, l4_raw);
    if state.stamp == want {
        Finding::ok(
            "stamp",
            format!(
                "config current (runtime {}, renderer {})",
                visible(&state.runtime),
                visible(&state.renderer)
            ),
        )
    } else {
        Finding::warn(
            "stamp",
            "config stale: the bundle or your override changed since the last setup (the next launch runs it)",
            setup,
        )
    }
}

/// No symlink in the prefix leads out of the state dir (design 16
/// decision 4): not into `/Users/*`, not to `/` (`z:`).
fn check_links(dirs: &GameDirs, gogid: &str) -> Finding {
    if !dirs.prefix.is_dir() {
        return Finding::ok("links", "no prefix yet");
    }
    let root = crate::state::data_root();
    let mut out = Vec::new();
    // `../../../game` stays in the game's dir, wherever that is.
    walk_links(&dirs.prefix, &[&root, &dirs.root], &dirs.prefix, &mut out);
    if out.is_empty() {
        return Finding::ok("links", "no links out of the state dir");
    }
    let first: Vec<String> = out
        .iter()
        .take(3)
        .map(|(p, t)| {
            format!(
                "{} -> {}",
                shown(p.strip_prefix(&dirs.prefix).unwrap_or(p)),
                shown(t)
            )
        })
        .collect();
    let more = out.len().saturating_sub(first.len());
    Finding::fail(
        "links",
        format!(
            "{} link(s) out of the state dir: {}{}",
            out.len(),
            first.join(", "),
            if more > 0 {
                format!(", +{more} more")
            } else {
                String::new()
            }
        ),
        format!("gogo mac-app setup {gogid} (turns home links into dirs, drops host drives)"),
    )
}

/// A game in a library (design 18 §6.1): where it is, and whether it's
/// there. No finding for a game under `games/`.
pub(crate) fn check_location(gogid: &str, dirs: &GameDirs) -> Option<Finding> {
    launch::recorded_location(gogid)?;
    Some(if dirs.root.is_dir() {
        Finding::ok("location", format!("in a library: {}", shown(&dirs.root)))
    } else {
        Finding::fail(
            "location",
            format!(
                "recorded at {}, which isn't there (a drive not mounted?)",
                shown(&dirs.root)
            ),
            if cfg!(target_os = "linux") {
                format!(
                    "mount it; if it is somewhere else now, `gogo linux-app move {gogid} \
                     --adopt <its dir>`; or `gogo apps remove {gogid}`"
                )
            } else {
                format!("mount it, or `gogo apps remove {gogid}`")
            },
        )
    })
}

/// A move of this game that didn't finish (design 18 §6.1): the game runs from
/// wherever `location` says, and what the move left waits for the next one.
pub(crate) fn check_interrupted_move(gogid: &str) -> Option<Finding> {
    let to = super::relocate::interrupted(gogid)?;
    Some(Finding::warn(
        "move",
        format!(
            "a move to {} is running or was interrupted, and may have left a copy there",
            shown(&to)
        ),
        format!(
            "if no move is running, `gogo linux-app move {gogid} <dir>` cleans up and tries again"
        ),
    ))
}

pub(crate) fn walk_links(
    dir: &Path,
    roots: &[&Path],
    prefix: &Path,
    out: &mut Vec<(PathBuf, PathBuf)>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        let Ok(ty) = e.file_type() else { continue };
        if ty.is_symlink() {
            let Ok(target) = std::fs::read_link(&p) else {
                continue;
            };
            let resolved = normalize(&p.parent().unwrap_or(prefix).join(&target));
            if !roots.iter().any(|r| resolved.starts_with(r)) {
                out.push((p, target));
            }
        } else if ty.is_dir() {
            walk_links(&p, roots, prefix, out);
        }
    }
}

/// Lexical `..`/`.` removal (the link target may not exist).
pub(crate) fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// Rosetta for the game's runtime (#82, [`catalog::runs_on`]); a portable
/// bundle's (`None`) is x86_64 like every runtime today.
fn check_rosetta(host: &Host, runtime: Option<&str>) -> Finding {
    let host = match &host.rosetta {
        None => return Finding::ok("rosetta", "not needed on this host"),
        Some(p) => catalog::HostArch::AppleSilicon {
            rosetta: p.exists(),
        },
    };
    let arch = runtime.map_or(catalog::Arch::X86_64Rosetta, catalog::runtime_arch);
    let which = visible(runtime.unwrap_or("the bundled runtime"));
    match (catalog::runs_on(arch, host), host) {
        (Err(e), _) => Finding::fail(
            "rosetta",
            format!("{which}: {e}"),
            "softwareupdate --install-rosetta --agree-to-license",
        ),
        (Ok(()), catalog::HostArch::AppleSilicon { rosetta: true }) => {
            Finding::ok("rosetta", "installed")
        }
        (Ok(()), _) => Finding::ok("rosetta", format!("not needed by {which}")),
    }
}

// — leftover Wine processes (#103) —

/// One process that belongs to the prefix.
#[derive(Debug, Clone, PartialEq)]
pub struct PrefixProc {
    pub pid: u32,
    pub name: String,
}

fn check_processes(dirs: &GameDirs, state: Option<&GameState>, stop: bool, gogid: &str) -> Finding {
    if !dirs.prefix.is_dir() {
        return Finding::ok("processes", "no prefix yet");
    }
    if let Some(pid) = live_launcher(&dirs.root) {
        return Finding::ok("processes", format!("the game is running (launcher {pid})"));
    }
    let found = prefix_procs(&dirs.prefix);
    if found.is_empty() {
        return Finding::ok("processes", "no Wine processes left in the prefix");
    }
    let list = |procs: &[PrefixProc]| {
        procs
            .iter()
            .map(|p| format!("{} {}", p.pid, visible(&p.name)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if !stop {
        return Finding::warn(
            "processes",
            format!(
                "{} Wine process(es) still running in the prefix with no launcher: {}",
                found.len(),
                list(&found)
            ),
            format!("gogo mac-app doctor {gogid} --stop-leftovers"),
        );
    }
    teardown(dirs, state);
    let left = prefix_procs(&dirs.prefix);
    if left.is_empty() {
        Finding::ok(
            "processes",
            format!(
                "stopped {} leftover Wine process(es): {}",
                found.len(),
                list(&found)
            ),
        )
    } else {
        Finding::fail(
            "processes",
            format!("still running after teardown: {}", list(&left)),
            "kill -KILL <pid> by hand, or log out".to_string(),
        )
    }
}

/// The launcher's teardown (#42, #103), prefix-scoped: `wineserver -k`
/// with the runtime setup last applied, then SIGKILL whatever is left.
fn teardown(dirs: &GameDirs, state: Option<&GameState>) {
    if let Some(rt) = state.and_then(|s| launch::resolve_ref(&s.runtime).ok()) {
        let _ = installer::stop_wineserver(&rt, &dirs.prefix);
    }
    for _ in 0..2 {
        let left = prefix_procs(&dirs.prefix);
        if left.is_empty() {
            return;
        }
        let _ = Command::new("kill")
            .arg("-KILL")
            .args(left.iter().map(|p| p.pid.to_string()))
            .status();
        std::thread::sleep(Duration::from_millis(300));
    }
}

/// What a launcher wrote of its start; the file lies in the game's folder.
fn launcher_start(record: &Path) -> Option<String> {
    String::from_utf8(super::guarded::read(record).ok()?).ok()
}

/// The pid of a running launcher of this game (`.launchers/<pid>` holding
/// its start time, as the launcher writes it), if any.
pub fn live_launcher(game_root: &Path) -> Option<u32> {
    live_in(&game_root.join(".launchers"))
}

/// The pid of a launcher that still looks whether it may start the game, or sets it up
/// first (`.starting/<pid>`, from launcher version
/// [`GUARDED_SINCE`](super::rebuild::GUARDED_SINCE) on). It may yet refuse, so the game
/// doesn't count as running.
pub fn starting_launcher(game_root: &Path) -> Option<u32> {
    live_in(&game_root.join(".starting"))
}

fn live_in(dir: &Path) -> Option<u32> {
    std::fs::read_dir(dir).ok()?.flatten().find_map(|e| {
        let pid: u32 = e.file_name().to_str()?.parse().ok()?;
        let start = launcher_start(&e.path())?;
        alive_since(pid, start.trim()).then_some(pid)
    })
}

/// Has the launcher with process id `pid` registered, and is it still that
/// process?
pub fn registered(game_root: &Path, pid: u32) -> bool {
    launcher_start(&game_root.join(".launchers").join(pid.to_string()))
        .is_some_and(|start| alive_since(pid, start.trim()))
}

/// Is `pid` alive, not a zombie, and the process that started at `start`, as
/// the launcher's `ps -o lstart=` says it? The launcher asks in the C locale and
/// UTC. One from before that asked in its own locale and zone, so a record that
/// differs is also compared in this process's, which a launcher it started
/// shares. A record in yet another never matches: it can't make a game look
/// running for good, and [`prefix_procs`] still finds one that is.
pub(crate) fn alive_since(pid: u32, start: &str) -> bool {
    let is = |fixed: bool| {
        let mut ps = Command::new("ps");
        ps.args(["-o", "stat=,lstart=", "-p", &pid.to_string()]);
        if fixed {
            ps.env("LC_ALL", "C").env("TZ", "UTC");
        }
        let out = ps.output().ok()?;
        let line = String::from_utf8_lossy(&out.stdout);
        let (stat, lstart) = line.trim().split_once(' ')?;
        (!stat.starts_with('Z')).then(|| lstart.trim() == start)
    };
    match is(true) {
        Some(false) => is(false) == Some(true),
        same => same == Some(true),
    }
}

/// Processes of this user that belong to `prefix`: its wineserver (cwd in
/// `/tmp/.wine-<uid>/server-<dev>-<ino>`, as the launcher finds it) and any
/// Wine process (name has `wine` or ends in `.exe`) whose cwd is inside the
/// prefix. Never this process.
pub fn prefix_procs(prefix: &Path) -> Vec<PrefixProc> {
    let Ok(canon) = prefix.canonicalize() else {
        return vec![];
    };
    let server = server_dir_suffix(&canon);
    let me = std::process::id();
    let mut out: Vec<PrefixProc> = cwds()
        .into_iter()
        .filter(|(pid, name, cwd)| {
            let lname = name.to_ascii_lowercase();
            let wine = lname.contains("wine") || lname.ends_with(".exe");
            *pid != me
                && (server
                    .as_ref()
                    .is_some_and(|s| cwd.to_string_lossy().ends_with(s.as_str()))
                    || (wine && (cwd.starts_with(&canon) || cwd.starts_with(prefix))))
        })
        .map(|(pid, name, _)| PrefixProc { pid, name })
        .collect();
    out.sort_by_key(|p| p.pid);
    out.dedup();
    out
}

/// `/.wine-<uid>/server-<dev>-<ino>`: the wineserver's cwd for `prefix`.
fn server_dir_suffix(prefix: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    let m = std::fs::metadata(prefix).ok()?;
    let uid = Command::new("id").arg("-u").output().ok()?;
    let uid = String::from_utf8_lossy(&uid.stdout).trim().to_string();
    Some(format!("/.wine-{uid}/server-{:x}-{:x}", m.dev(), m.ino()))
}

/// `(pid, name, cwd)` of this user's processes.
#[cfg(target_os = "macos")]
fn cwds() -> Vec<(u32, String, PathBuf)> {
    let Ok(uid) = Command::new("id").arg("-u").output() else {
        return vec![];
    };
    let uid = String::from_utf8_lossy(&uid.stdout).trim().to_string();
    let Ok(out) = Command::new("/usr/sbin/lsof")
        .args(["-a", "-d", "cwd", "-u", &uid, "-Fpcn"])
        .output()
    else {
        return vec![];
    };
    let mut procs = Vec::new();
    let (mut pid, mut name) = (0u32, String::new());
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        match line.split_at_checked(1) {
            Some(("p", v)) => pid = v.parse().unwrap_or(0),
            Some(("c", v)) => name = v.to_string(),
            Some(("n", v)) if pid != 0 => procs.push((pid, name.clone(), PathBuf::from(v))),
            _ => {}
        }
    }
    procs
}

#[cfg(not(target_os = "macos"))]
fn cwds() -> Vec<(u32, String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir("/proc") else {
        return vec![];
    };
    entries
        .flatten()
        .filter_map(|e| {
            let pid: u32 = e.file_name().to_str()?.parse().ok()?;
            let cwd = std::fs::read_link(e.path().join("cwd")).ok()?;
            let name = std::fs::read_to_string(e.path().join("comm")).ok()?;
            Some((pid, name.trim().to_string(), cwd))
        })
        .collect()
}

// — the last launch (#77) —

/// How much of each end of a run log [`check`] reads: gogo's lines are there.
const LOG_ENDS: u64 = 64 << 10;

impl How<'_> {
    fn check_log(&self, gogid: &str) -> Finding {
        let dir = self.host.logs.join(gogid);
        if self.limits.is_none() {
            return check_log(&dir);
        }
        check_log_by(&dir, |run| {
            // `latest.log` is a link to a run beside it.
            let run = match std::fs::read_link(run) {
                Ok(to) if to.components().count() == 1 => dir.join(to.file_name()?),
                Ok(_) => return None,
                Err(_) => run.to_path_buf(),
            };
            let raw = guarded::read_ends(&run, LOG_ENDS).ok()?;
            Some(String::from_utf8_lossy(&raw).into_owned())
        })
    }
}

pub(crate) fn check_log(dir: &Path) -> Finding {
    check_log_by(dir, |run| std::fs::read_to_string(run).ok())
}

fn check_log_by(dir: &Path, read: impl Fn(&Path) -> Option<String>) -> Finding {
    let latest = dir.join("latest.log");
    let run = if latest.is_file() {
        Some(latest)
    } else {
        let mut runs: Vec<PathBuf> = std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| {
                p.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
                    n.ends_with(".log") && n.as_bytes().first().is_some_and(u8::is_ascii_digit)
                })
            })
            .collect();
        runs.sort();
        runs.pop()
    };
    let Some(run) = run else {
        return Finding::ok("log", "no launches yet");
    };
    let Some(raw) = read(&run) else {
        return Finding::ok("log", format!("{} unreadable", shown(&run)));
    };
    let field = |k: &str| {
        raw.lines()
            .rev()
            .find_map(|l| l.strip_prefix(&format!("# {k}: ")))
            .map(visible)
    };
    // Wine's output: between the header's and the footer's `# ---`.
    let output: Vec<&str> = raw
        .lines()
        .scan(0, |n, l| {
            if l == "# ---" {
                *n += 1;
                return Some(None);
            }
            Some((*n == 1).then_some(l))
        })
        .flatten()
        .collect();
    let tail: Vec<String> = output[output.len().saturating_sub(5)..]
        .iter()
        .map(|l| visible(&l.replace('\t', " ").chars().take(160).collect::<String>()))
        .collect();
    let started = field("started").unwrap_or_default();
    let run = std::fs::canonicalize(&run).unwrap_or(run);
    let mut finding = match field("exit") {
        Some(exit) if exit == "0" => Finding::ok("log", format!("last run ({started}) exited 0")),
        Some(exit) => Finding::warn(
            "log",
            format!(
                "last run ({started}) exited {exit} after {}",
                field("duration").unwrap_or_else(|| "?".into())
            ),
            format!("read {}", shown(&run)),
        ),
        None => Finding::warn(
            "log",
            format!("last run ({started}) has no exit line: still running, or the launcher died"),
            format!("read {}", shown(&run)),
        ),
    };
    if finding.level != Level::Ok {
        finding.detail = tail;
    }
    finding
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn normalize_is_lexical() {
        assert_eq!(
            normalize(Path::new("/s/games/1/prefix/drive_c/GOG/../../../game")),
            Path::new("/s/games/1/game")
        );
        assert_eq!(
            normalize(Path::new("/s/p/dosdevices/../drive_c")),
            Path::new("/s/p/drive_c")
        );
    }

    /// `ps -o lstart=` of this process with `env`.
    #[cfg(target_os = "macos")]
    fn lstart(env: &[(&str, &str)]) -> String {
        let mut ps = Command::new("ps");
        ps.args(["-o", "lstart=", "-p", &std::process::id().to_string()]);
        let out = ps.envs(env.iter().copied()).output().unwrap();
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_launcher_is_live_by_its_start_in_c_and_utc_or_as_we_say_it() {
        let me = std::process::id();
        let (fixed, ours) = (lstart(&[("LC_ALL", "C"), ("TZ", "UTC")]), lstart(&[]));
        assert!(alive_since(me, &fixed));
        assert!(alive_since(me, &ours), "an older launcher's record");
        assert!(!alive_since(me, "Thu Jan  1 00:00:00 1970"));
        // Neither: not running, rather than running for good.
        for other in [("LC_ALL", "fr_FR.UTF-8"), ("TZ", "Asia/Kathmandu")] {
            let other = lstart(&[other]);
            if other != fixed && other != ours {
                assert!(!alive_since(me, &other), "{other}");
            }
        }
    }

    /// #1188: doctor looks for the version setup runs, and its hint can help.
    #[cfg(target_os = "macos")]
    #[test]
    fn the_renderer_check_follows_the_store() {
        let _g = crate::test_util::env_lock();
        let home = tempfile::tempdir().unwrap();
        // SAFETY: env mutation under the env mutex.
        unsafe { std::env::set_var("GOGO_HOME", home.path()) };
        let rt = renderer::test_store(&["dxmt/v0.70"]);
        let dirs = GameDirs::at(home.path().join("game"));
        let eff = "schema = 1\ngogid = \"1\"\ntitle = \"T\"\nruntime = \"winecx/24.0.7_7\"\n\
                   renderer = \"dxmt\"\nexe = 'C:\\GOG\\T\\t.exe'\nworkdir = 'C:\\GOG\\T'\n\
                   [gogo]\npath = \"/g\"\nstate = \"/s\"\n";
        let eff = LaunchToml::parse(eff, Path::new("t")).unwrap();
        let check = |r: &str| {
            let mut f = Vec::new();
            check_renderer(r, Ok(&rt), &eff, &dirs, "", "1", &mut f);
            let f = f.pop().unwrap();
            (f.message, f.hint.unwrap_or_default())
        };
        let (unversioned, pin, gone) = (check("dxmt"), check("dxmt/v0.80"), check("dxmt/v0.1"));
        unsafe { std::env::remove_var("GOGO_HOME") };
        let setup = "gogo mac-app setup 1";
        assert_eq!(
            unversioned.0,
            "derived runtime winecx/24.0.7_7+dxmt-v0.70 is not in the store"
        );
        assert_eq!(unversioned.1, setup);
        assert_eq!(pin.0, "dxmt/v0.80 is not in the renderer store");
        assert_eq!(pin.1, setup);
        assert_eq!(gone.0, "dxmt/v0.1 is not in the renderer store");
        assert_eq!(gone.1, "gogo mac-app --retarget 1 --renderer dxmt");
    }

    #[test]
    fn log_footer_and_tail() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(check_log(tmp.path()).message, "no launches yet");
        std::fs::write(
            tmp.path().join("20261023-120000-42.log"),
            "# gogo run log: T (1)\n# started: 2026-10-23 12:00:00 +0200\n# ---\n\
             a\nerr:d3d:x\n# ---\n# exit: 3\n# duration: 2s\n",
        )
        .unwrap();
        let f = check_log(tmp.path());
        assert_eq!(f.level, Level::Warn);
        assert_eq!(
            f.message,
            "last run (2026-10-23 12:00:00 +0200) exited 3 after 2s"
        );
        assert_eq!(f.detail, ["a", "err:d3d:x"]);
        std::os::unix::fs::symlink("20261023-120000-42.log", tmp.path().join("latest.log"))
            .unwrap();
        assert_eq!(check_log(tmp.path()).level, Level::Warn);
        std::fs::write(
            tmp.path().join("20261023-130000-43.log"),
            "# started: x\n# ---\n# ---\n# exit: 0\n",
        )
        .unwrap();
        std::fs::remove_file(tmp.path().join("latest.log")).unwrap();
        assert_eq!(check_log(tmp.path()).level, Level::Ok);
    }
}
