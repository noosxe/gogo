//! gogo-gui: the desktop GUI binary (docs/design/24-gui-architecture.md §2, design 25).
//!
//! It draws a skin over the app model and puts it in a window, picking the renderer. The
//! model runs on [`core::CoreBackend`], over `gogo-core`: for now the library and game
//! pages, sign-in and downloads.
//!
//! - `gogo-gui [--dev <skin dir>]` opens the window. With `--dev` the folder is
//!   watched and reloaded; a broken edit keeps the last good skin and shows why.
//! - `gogo-gui --skin <name>` opens it with an installed skin, for this run only.
//!   `--skin default` is the way out of an unusable one.
//! - `gogo-gui --big-screen` opens it drawn larger, for this run only.
//! - `gogo-gui --import-skin <folder or zip> [--replace]` installs a skin without a
//!   window, and `gogo-gui --list-skins` lists the installed ones.
//! - `gogo-gui --render-png <out>` draws a route without a window, on vello_cpu.
//! - `gogo-gui --check-skin <dir>` prints what the loader finds.
//!
//! `GOGO_GUI_RENDERER=auto|gpu|cpu` picks the window's renderer (design 24 §4). Exit
//! codes: 0, 1 on failure (skin errors included), 2 on usage.
//!
//! `--fixture` (the window on fictional data) and `--render-png` need a build with the
//! `fixture` feature. Only that build has `--fixture-state`, which shows the fictional
//! data empty, signed out, loading, failed or with long content.
//!
//! Agents never run the window on the host display: `scripts/gui-headless.sh`, and only
//! with `--fixture`: without it the window reads the real account. A fictional run has
//! installed skins only under `GOGO_HOME`.
#![deny(unsafe_code)]

mod act;
mod app;
mod check;
mod colors;
mod core;
mod data;
mod desktop;
mod dialog;
mod inspector;
mod page;
mod palette;
mod panel;
mod plain;
mod popup;
mod prefs;
mod render;
#[cfg(test)]
mod s1;
mod skins;
#[cfg(feature = "fixture")]
mod targets;
mod toast;

use std::io::IsTerminal as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use gogo_skin::SkinPackage;
use gogo_ui_shell::{RendererChoice, Shell};
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Layer as _, filter::FilterExt as _, filter::filter_fn};

const USAGE: u8 = 2;

/// The size `--render-png` draws, in logical px: the size of the golden images.
#[cfg(feature = "fixture")]
const PNG_SIZE: (f32, f32) = (960.0, 600.0);

#[derive(Debug, Parser)]
#[command(name = "gogo-gui", version, about = "The gogo desktop GUI")]
struct Cli {
    /// Run on fictional data (a build with the `fixture` feature).
    #[arg(long)]
    fixture: bool,

    /// Give the fictional library this many games.
    #[arg(long, value_name = "COUNT", value_parser = clap::value_parser!(u32).range(..=100_000))]
    fixture_games: Option<u32>,

    /// Show the fictional data in this state, with `--fixture` or `--render-png`.
    #[cfg(feature = "fixture")]
    #[arg(long, value_name = "STATE", value_parser = clap::builder::PossibleValuesParser::new(
        gogo_gui_model::fixture::STATES.map(|s| s.name())))]
    fixture_state: Option<String>,

    /// Draw the skin in this folder and reload it when it changes.
    #[arg(long, value_name = "DIR", conflicts_with_all = ["render_png", "check_skin"])]
    dev: Option<PathBuf>,

    /// Draw one route of fictional data into a PNG, without a window.
    #[arg(long, value_name = "OUT", conflicts_with = "check_skin")]
    render_png: Option<PathBuf>,

    /// The route `--render-png` draws, inside the shell as the window does. `shell` is
    /// the page the fictional data starts on.
    #[arg(long, requires = "render_png", default_value = "shell")]
    route: String,

    /// Device pixels per logical pixel for `--render-png`.
    #[arg(long, requires = "render_png", default_value_t = 1,
          value_parser = clap::value_parser!(u8).range(1..=4))]
    scale: u8,

    /// A built-in or installed skin's name: the window uses it for this run,
    /// `--render-png` draws it. `--render-png` also takes a skin's folder, written with a `/`.
    #[arg(long, value_name = "NAME", conflicts_with_all = ["dev", "check_skin"])]
    skin: Option<String>,

    /// Draw dark or light, where the skin can: the window for this run only, or
    /// `--render-png`.
    #[arg(long, value_name = "MODE", value_parser = ["dark", "light"],
          conflicts_with_all = ["check_skin", "import_skin", "list_skins"])]
    mode: Option<String>,

    /// Draw the window larger, for a screen seen from a distance, for this run only.
    #[arg(long,
          conflicts_with_all = ["check_skin", "render_png", "import_skin", "list_skins"])]
    big_screen: bool,

    /// Install the skin in this folder or zip, without a window.
    #[arg(long, value_name = "PATH",
          conflicts_with_all = ["dev", "check_skin", "render_png", "skin", "list_skins"])]
    import_skin: Option<PathBuf>,

    /// Let `--import-skin` replace an installed skin of the same name.
    #[arg(long, requires = "import_skin")]
    replace: bool,

    /// List the built-in and installed skins.
    #[arg(long, conflicts_with_all = ["dev", "check_skin", "render_png", "skin"])]
    list_skins: bool,

    /// Load the skin in this folder and print what is wrong with it.
    #[arg(long, value_name = "DIR")]
    check_skin: Option<PathBuf>,
}

/// Every event is scrubbed on its way out (design 07 §4).
struct Scrubbing<M>(M);

impl<'a, M: MakeWriter<'a>> MakeWriter<'a> for Scrubbing<M> {
    type Writer = gogo::redact::ScrubbedLine<M::Writer>;

    fn make_writer(&'a self) -> Self::Writer {
        gogo::redact::ScrubbedLine::new(self.0.make_writer())
    }
}

/// The log subscriber. Whatever `filter` asks for, the records
/// [`gogo::redact::log_record_allowed`] refuses are never written, and the rest go
/// through [`Scrubbing`].
fn subscriber<W>(filter: EnvFilter, writer: W, ansi: bool) -> impl tracing::Subscriber + Send + Sync
where
    W: for<'a> MakeWriter<'a> + Send + Sync + 'static,
{
    let allowed = filter_fn(|meta| gogo::redact::log_record_allowed(meta.target(), meta.level()));
    tracing_subscriber::registry().with(
        tracing_subscriber::fmt::layer()
            .with_writer(Scrubbing(writer))
            .with_ansi(ansi)
            .with_filter(filter.and(allowed)),
    )
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    subscriber(
        EnvFilter::try_from_default_env().unwrap_or_else(|_| "warn".into()),
        std::io::stderr,
        std::io::stderr().is_terminal(),
    )
    .init();
    gogo_skin::expr::set_text_hooks(plain::SKIN_HOOKS);

    if let Some(dir) = &cli.check_skin {
        return if check::run(dir) {
            ExitCode::SUCCESS
        } else {
            ExitCode::FAILURE
        };
    }
    if !cfg!(feature = "fixture") && (cli.fixture || cli.render_png.is_some()) {
        eprintln!("gogo-gui was built without fictional data (the `fixture` feature)");
        return ExitCode::from(USAGE);
    }
    #[cfg(feature = "fixture")]
    if let Err(e) = fixture_state(&cli) {
        eprintln!("{e}");
        return ExitCode::from(USAGE);
    }
    if cli.import_skin.is_some() || cli.list_skins {
        let Some(skins) = skins::Skins::resolve(cli.fixture) else {
            eprintln!("--fixture has a skin folder only under GOGO_HOME");
            return ExitCode::from(USAGE);
        };
        return match &cli.import_skin {
            Some(source) => import_skin(&skins, source, cli.replace),
            None => list_skins(&skins),
        };
    }
    if cli.render_png.is_none() && cli.skin.as_deref().is_some_and(|s| s.contains('/')) {
        eprintln!("--skin takes an installed skin's name; --dev draws a folder");
        return ExitCode::from(USAGE);
    }
    let done = match &cli.render_png {
        Some(out) => render_png(out, &cli),
        None => match renderer_choice() {
            Ok(choice) => window(&cli, choice),
            Err(e) => {
                eprintln!("GOGO_GUI_RENDERER: {e}");
                return ExitCode::from(USAGE);
            }
        },
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("gogo-gui: {e}");
            ExitCode::FAILURE
        }
    }
}

/// `--import-skin`: what the window's "Import skin…" does, for a script or a terminal.
fn import_skin(skins: &skins::Skins, source: &Path, replace: bool) -> ExitCode {
    let installed = skins.folder.read(source).and_then(|candidate| {
        let unsynced = skins.folder.install(&candidate, replace)?;
        Ok((candidate, unsynced))
    });
    match installed {
        Ok((candidate, unsynced)) => {
            if let Some(e) = unsynced {
                eprintln!("warning: installed, but the skin folder was not synced: {e}");
            }
            for warning in &candidate.warnings {
                eprintln!("warning: {warning}");
            }
            let version = &candidate.manifest.version;
            println!("installed {} {version}", candidate.name());
            ExitCode::SUCCESS
        }
        Err(e) => {
            for line in e.lines() {
                eprintln!("{line}");
            }
            if matches!(e, gogo_skin::ImportError::Exists { .. }) {
                eprintln!("--replace replaces it");
            }
            ExitCode::FAILURE
        }
    }
}

/// `--list-skins`: the built-in skins, then the installed ones.
fn list_skins(skins: &skins::Skins) -> ExitCode {
    for built_in in gogo_skins::builtin() {
        match SkinPackage::from_files(built_in.name, built_in.to_files()) {
            Ok(package) => {
                let manifest = &package.manifest;
                let (version, title) = (&manifest.version, &manifest.title);
                println!("{}\t{version}\t{title}\tbuilt-in", built_in.name);
            }
            Err(_) => println!("{}\t-\t(does not load)\tbuilt-in", built_in.name),
        }
    }
    for name in skins.folder.names() {
        match skins.folder.describe(&name).about {
            // A title is the skin author's: one line, with nothing that hides or
            // reorders text.
            Some((title, version)) => {
                let title = plain::line(&title);
                println!("{name}\t{version}\t{title}");
            }
            None => println!("{name}\t-\t(does not load)"),
        }
    }
    ExitCode::SUCCESS
}

fn renderer_choice() -> Result<RendererChoice, gogo_ui_shell::UnknownRenderer> {
    match std::env::var("GOGO_GUI_RENDERER") {
        Ok(name) if !name.is_empty() => name.parse(),
        _ => Ok(RendererChoice::Auto),
    }
}

type Failure = Box<dyn std::error::Error>;

#[cfg(feature = "fixture")]
fn games(cli: &Cli) -> Option<usize> {
    cli.fixture_games.map(|n| n as usize)
}

/// The state `--fixture-state` picks, if the other arguments allow it.
#[cfg(feature = "fixture")]
fn fixture_state(cli: &Cli) -> Result<Option<gogo_gui_model::fixture::FixtureState>, String> {
    use gogo_gui_model::fixture::FixtureState;
    let Some(name) = &cli.fixture_state else {
        return Ok(None);
    };
    let state = FixtureState::named(name).ok_or_else(|| format!("no fixture state `{name}`"))?;
    if !cli.fixture && cli.render_png.is_none() {
        return Err("--fixture-state needs --fixture or --render-png".to_owned());
    }
    if cli.fixture_games.is_some() && state != FixtureState::Long {
        return Err(format!(
            "--fixture-games sizes only the `long` state, not `{name}`"
        ));
    }
    if cli.render_png.is_some() && matches!(state, FixtureState::Loading | FixtureState::Error) {
        return Err(format!(
            "--render-png draws the skin only; the `{name}` state is the window's own"
        ));
    }
    Ok(Some(state))
}

#[cfg(feature = "fixture")]
fn render_png(out: &Path, cli: &Cli) -> Result<(), Failure> {
    let mut data = data::Data::fixture_in(|| {}, games(cli), fixture_state(cli)?)?;
    let mut page = page::Page::new()?;
    if let Some(skin) = &cli.skin {
        let loaded = if skin.contains('/') {
            page.choose(Path::new(skin))
        } else if let Some(built_in) = gogo_skins::named(skin) {
            page.choose_built_in(built_in)
        } else {
            let installed = skins::Skins::resolve(true).and_then(|s| s.folder.path(skin));
            let dir = installed.ok_or_else(|| format!("no skin `{skin}` is installed"))?;
            page.choose(&dir)
        };
        loaded.map_err(|lines| lines.join("\n"))?;
    }
    // The `settings` source names the built-in skin being drawn, as the window's does.
    let drawn = cli.skin.as_deref().unwrap_or(skins::DEFAULT);
    if gogo_skins::named(drawn).is_some() {
        data.offer_skin(data::SkinSetting {
            value: drawn.to_owned(),
            choices: skins::built_in_names(),
            stored: false,
            importable: false,
        });
    }
    page.want = mode(cli);
    // What the window draws: the shell, with the route in its outlet.
    if cli.route != "shell" {
        data.open(&cli.route)?;
    }
    let list = page.draw(&mut data, "shell", PNG_SIZE)?;
    let image = gogo_render_cpu::CpuRenderer::new().render_to_rgba(
        &list,
        &data.images(),
        f64::from(cli.scale),
    )?;

    let file = std::io::BufWriter::new(std::fs::File::create(out)?);
    let mut encoder = png::Encoder::new(file, image.width, image.height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&image.rgba)?;
    writer.finish()?;
    Ok(())
}

/// Unreachable: `main` refuses the arguments first.
#[cfg(not(feature = "fixture"))]
fn render_png(_out: &Path, _cli: &Cli) -> Result<(), Failure> {
    Err("built without fictional data".into())
}

fn window(cli: &Cli, choice: RendererChoice) -> Result<(), Failure> {
    let shell = Shell::new()?;
    #[cfg(feature = "fixture")]
    if cli.fixture {
        let waker = shell.waker();
        let data = data::Data::fixture_in(move || waker.wake(), games(cli), fixture_state(cli)?)?;
        let app = app::App::new(cli.dev.as_deref(), data)?
            .with_skins(skins::Skins::resolve(true), cli.skin.as_deref())
            .with_prefs(prefs(cli, true))
            .with_targets(
                targets::wanted(cli.fixture, std::env::var_os(targets::ENV))
                    .map(targets::Targets::at),
            );
        shell.run(app, choice)?;
        return Ok(());
    }
    // The engine's work runs here; the UI thread only reads what arrives.
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    let (data, closing) = engine_data(&shell, runtime.handle())?;
    // Not for fictional data, which looks the same on every machine.
    let waker = shell.waker();
    let desktop = desktop::Desktop::watch(move || waker.wake());
    let chosen = shell.waker();
    let ran = app::App::new(cli.dev.as_deref(), data)
        .map(|app| {
            app.with_skins(skins::Skins::resolve(false), cli.skin.as_deref())
                .with_prefs(prefs(cli, false))
                .with_desktop(desktop)
                .with_chooser(desktop::PortalChooser, move || chosen.wake())
        })
        .map_err(Failure::from)
        .and_then(|app| shell.run(app, choice).map_err(Failure::from));
    // Stopped by their tokens, so that what is on disk can be resumed.
    let (actions, downloads, installs) = closing;
    runtime.block_on(core::shutdown(&actions, &downloads, &installs));
    // A keychain nobody answers parks its thread: do not wait for it.
    runtime.shutdown_background();
    ran
}

/// `--mode`.
fn mode(cli: &Cli) -> Option<gogo_skin::Mode> {
    cli.mode.as_deref().and_then(gogo_skin::Mode::from_name)
}

/// The window's own settings, as kept and as the command line has them.
fn prefs(cli: &Cli, fictional: bool) -> prefs::Prefs {
    prefs::Prefs::load(skins::state_folder(fictional))
        .big_screen_once(cli.big_screen)
        .mode_once(mode(cli))
}

/// What closing the app waits for.
type Closing = (
    Arc<core::Actions>,
    Arc<core::Downloads>,
    Arc<core::Installs>,
);

fn engine_data(
    shell: &Shell,
    runtime: &tokio::runtime::Handle,
) -> Result<(data::Data, Closing), Failure> {
    let engine = Arc::new(core::Engine::new(core::parts()?));
    let arrived = shell.waker();
    let art = core::art::ArtStore::new(
        Arc::clone(&engine),
        runtime.clone(),
        Arc::new(core::art::gog_images),
        core::cover_cache(),
        move || arrived.wake(),
    )?;
    let backend = core::CoreBackend::new(engine, runtime.clone(), Some(art.clone()));
    let waker = shell.waker();
    let downloads = backend.downloads();
    let installs = backend.installs();
    let actions = backend.actions();
    let data = data::Data::core(backend, Some(art), move || waker.wake());
    Ok((data, (actions, downloads, installs)))
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use super::*;

    #[derive(Clone, Default)]
    struct Buf(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Buf {
        fn write(&mut self, b: &[u8]) -> io::Result<usize> {
            self.0.lock().expect("buffer").extend_from_slice(b);
            Ok(b.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl<'a> MakeWriter<'a> for Buf {
        type Writer = Buf;
        fn make_writer(&'a self) -> Buf {
            self.clone()
        }
    }

    #[test]
    fn no_filter_turns_on_gog_warps_sign_in_line() {
        const CODE: &str = "FAKE-Code_0123456789abcdefXYZ";
        // The bridge `init` installs; here it feeds the scoped subscriber.
        let _ = tracing_log::LogTracer::init();
        log::set_max_level(log::LevelFilter::Trace);
        let buf = Buf::default();
        let sub = subscriber(EnvFilter::new("trace,gog_warp=trace"), buf.clone(), false);
        tracing::subscriber::with_default(sub, || {
            log::debug!(target: "gog_warp::core", "Requesting token with code {}", CODE);
            log::warn!(target: "gog_warp::core", "a warning stays");
        });
        let out = String::from_utf8(buf.0.lock().expect("buffer").clone()).expect("utf-8");
        assert!(out.contains("a warning stays"), "{out}");
        assert!(!out.contains(CODE), "{out}");
    }
}
