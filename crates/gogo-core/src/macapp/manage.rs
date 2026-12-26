//! What `gogo mac-app compat` reports: a game's effective compat config and
//! where each value comes from.

use std::path::PathBuf;

use serde::Serialize;

use super::compat::{self, CompatEntry, Effective, Layer};
use super::error::MacAppError;
use super::launch::{self, GameDirs, GameState, LaunchToml};
use super::{portable, renderer, verbs};

/// One `[[variant]]` of the baked TOML (#85).
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct VariantLine {
    pub name: String,
    pub exe: String,
    pub workdir: String,
    pub args: Vec<String>,
    /// The TOML's own entry point.
    pub default: bool,
    /// What runs; none is when the `variant` asked for doesn't exist (setup
    /// refuses it).
    pub selected: bool,
}

/// The renderer setup applies and why (#70).
#[derive(Debug, Clone, PartialEq)]
pub struct RendererLine {
    pub reason: String,
    /// What the last setup applied, after any fallback; a portable bundle's
    /// own.
    pub applied: String,
}

/// `gogo mac-app compat <gogid>`.
#[derive(Debug, Clone)]
pub struct CompatReport {
    pub gogid: String,
    pub user_file: PathBuf,
    /// L1 (the baked verbs), L3 and L4, and the renderer traced back to its
    /// layer. For a [`portable`](Self::portable) bundle: what a rebuild would
    /// use, not what it runs.
    pub effective: Effective,
    /// `None` when there is no bundle, or its TOML can't be read.
    pub renderer: Option<RendererLine>,
    pub variants: Vec<VariantLine>,
    pub variant_error: Option<String>,
    /// The portable bundle (#84) whose launcher set this game up: its config
    /// was baked whole at build, so L3/L4 edits since then don't reach it.
    pub portable: Option<PathBuf>,
    pub warnings: Vec<String>,
}

/// The game's effective compat config and where each value comes from. Reads
/// only. `env` values are in the clear, secret ones too
/// ([`compat::is_secret`]).
pub fn compat(gogid: &str) -> Result<CompatReport, MacAppError> {
    compat::validate_gogid(gogid)?;
    let user_file = compat::user_path(gogid);
    let db = compat::db_entry(gogid);
    let user = compat::load_user(gogid)?;
    // L1: the verbs the built bundle baked (the only L1 field shown here; the
    // rest of L0–L2 lives in the bundle TOML).
    let auto = CompatEntry {
        verbs: verbs::baked(gogid),
        ..Default::default()
    };
    let effective = compat::merge(&[
        (Layer::Auto, &auto),
        (Layer::Db, &db.entry),
        (Layer::User, &user.entry),
    ]);
    let warnings = db
        .warnings
        .iter()
        .map(|w| format!("compat DB: {w}"))
        .chain(
            user.warnings
                .iter()
                .map(|w| format!("{}: {w}", user_file.display())),
        )
        .collect();
    let dirs = GameDirs::for_game(gogid)?;
    let mut report = CompatReport {
        gogid: gogid.to_string(),
        user_file,
        effective,
        renderer: None,
        variants: Vec::new(),
        variant_error: None,
        portable: portable::portable_target(gogid),
        warnings,
    };
    // The bundle setup recorded, else the portable one.
    let (bundle, applied) = match GameState::load(&dirs.state_toml)? {
        Some(state) => (state.bundle_now(), Some(state.renderer)),
        None => match &report.portable {
            Some(bundle) => (bundle.clone(), None),
            None => return Ok(report),
        },
    };
    let toml = bundle.join("Contents/Resources/gogo-launch.toml");
    if let Ok(raw) = std::fs::read_to_string(&toml)
        && let Ok(baked) = LaunchToml::parse(&raw, &toml)
    {
        report.add_baked(&dirs, &baked, applied);
    }
    Ok(report)
}

impl CompatReport {
    /// The renderer and the variants, from the bundle's TOML. `applied`: the
    /// renderer the last setup applied; `None` for a portable bundle.
    fn add_baked(&mut self, dirs: &GameDirs, baked: &LaunchToml, applied: Option<String>) {
        let set_up = applied.is_some();
        self.renderer = Some(match applied {
            // L4, else what the bundle baked, traced back to its layer.
            Some(applied) => {
                let game = baked
                    .tree_name()
                    .map(|n| dirs.prefix.join("drive_c/GOG").join(n));
                let exe = launch::windows_to_unix(&dirs.prefix, &baked.exe);
                let (effective, reason) = renderer::explain(
                    &self.gogid,
                    &baked.renderer,
                    game.as_deref().filter(|g| g.is_dir()),
                    exe.as_deref().filter(|e| e.is_file()),
                );
                self.effective.renderer = Some(effective);
                RendererLine { reason, applied }
            }
            None => RendererLine {
                reason: format!("{} (baked into the portable bundle)", baked.renderer),
                applied: baked.renderer.clone(),
            },
        });
        let default = baked.default_variant().map(|v| v.name.clone());
        let selected = match self.effective.variant.as_ref().filter(|_| set_up) {
            Some(name) => match baked.select_variant(&name.value) {
                Ok(_) => Some(name.value.clone()),
                Err(e) => {
                    self.variant_error = Some(e);
                    None
                }
            },
            None => default.clone(),
        };
        self.variants = baked
            .variants
            .iter()
            .map(|v| VariantLine {
                name: v.name.clone(),
                exe: v.exe.clone(),
                workdir: v.workdir.clone(),
                args: v.args.clone(),
                default: default.as_deref() == Some(v.name.as_str()),
                selected: selected.as_deref() == Some(v.name.as_str()),
            })
            .collect();
    }
}
