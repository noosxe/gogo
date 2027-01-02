//! `gogo mac-app` pipeline (`docs/design/10` §2): resolve runtime → stage
//! prefix → silent install → locate entry point → write launcher + plist →
//! ad-hoc codesign. Synchronous by design — the heavy steps are child
//! processes and fs copies; the CLI runs it on a blocking thread.
//!
//! gogo tracks nothing after conversion (design 10 boundary): no install
//! records, no update detection — the bundle is the artifact.

pub mod apps;
pub mod build_record;
pub mod bundle;
pub mod compat;
pub mod d3dmetal;
pub mod doctor;
pub mod error;
pub mod goggame;
pub mod guarded;
pub mod info;
pub mod installer;
pub mod interpret;
pub mod launch;

use serde_json::Value;
pub mod catalog;
pub mod ddraw;
pub mod lutris;
pub mod manage;
pub mod moved;
pub mod on_disk;
pub mod pe;
pub mod place;
pub mod portable;
pub mod prompt;
pub mod rebuild;
pub mod relocate;
pub mod renderer;
pub mod runtime;
pub mod setup;
pub mod store;
pub mod tools;
pub mod update_hint;
pub mod verbs;
pub mod vulkan;

use std::path::{Path, PathBuf};

use crate::engine::events::ProgressEvent;
use crate::gog::content::Content;

pub use error::MacAppError;
pub use prompt::{PromptAnswer, PromptFn, PromptKind, PromptSpec};
pub use renderer::{Renderer, RendererChoice};
pub use runtime::{RuntimeMode, RuntimeOptions};

use bundle::{Bundle, CodesignPolicy};

/// Everything resolved before any long step runs — also the plan summary the
/// CLI shows for confirmation.
#[derive(Debug, Clone)]
pub struct MacAppPlan {
    pub bundle: Bundle,
    pub bundle_path: PathBuf,
    /// An app was at `bundle_path` when planning; [`execute`] replaces it only with
    /// `overwrite`.
    pub replaces: bool,
    /// `--yes`.
    pub overwrite: bool,
    /// Replace whatever is at `bundle_path`, not only an app of this game: its folder and
    /// name were both given. [`plan`] leaves it off.
    pub replace_any: bool,
    pub display: String,
    pub slug: String,
    pub runtime: runtime::Runtime,
    /// `None` in the depot lane (design 15 D3: the tree replaces the install).
    pub installer: Option<installer::InstallPlan>,
    /// Depot lane: the source tree and its size on disk.
    pub game_tree: Option<PathBuf>,
    pub game_tree_bytes: u64,
    /// Estimated final size: runtime tree + installer parts (offline lane) or
    /// runtime + tree (depot lane).
    pub estimated_bytes: u64,
    /// The recipe choice carried to `execute` (resolved post-install).
    /// The recipe selected at plan time (§6 step 2); applied post-install.
    pub recipe: Option<SelectedRecipe>,
    /// `(id, version)` when `plan` downloaded a catalog runtime into the
    /// store (§6 step 3) — shown on the confirmation screen.
    pub runtime_downloaded: Option<(String, String)>,
    /// The runtime came from `--runtime` (a value, or a pick in its menu),
    /// not the `auto` ladder: it replaces an L4 `runtime` (#110).
    pub runtime_flag: bool,
    /// Lutris API base override (tests; see `MacAppOptions::lutris_base`).
    pub lutris_base: Option<String>,
    /// `--renderer` as given; applied at plan time (depot lane) or after
    /// the install (installer lane).
    pub renderer_choice: RendererChoice,
    /// The renderer the bundle will bake (#70), when the game files are
    /// known at plan time (depot lane). The installer lane decides after the
    /// install and reports it as a `RendererSelected` event.
    pub renderer: Option<renderer::Selection>,
    /// v2 bundles (design 16): the per-game state dirs the build writes
    /// into. The depot lane knows its gogid up front; the installer lane
    /// builds in a staging dir and moves it to `games/<gogid>/` once the
    /// install reveals the id. A portable build (#84) runs in a staging dir
    /// next to the bundle and removes it at the end.
    pub state: launch::GameDirs,
    /// The checked `library.dir`, for the installer lane's final place.
    pub library: Option<launch::Library>,
    /// `--portable` (#84): a self-contained bundle for another Mac.
    pub portable: bool,
    /// Depot lane: the game's GOG id (installer lane: found post-install).
    pub gogid: Option<String>,
    /// `[gogo] path` for the launcher (decision 2).
    pub gogo_path: PathBuf,
    /// L1 winetricks verbs from the tree's imports (#72). Depot lane only:
    /// the installer lane scans once the install is done.
    pub auto_verbs: Option<Vec<verbs::AutoVerb>>,
    /// L3 merged with L4 for the game (#74), when its id is known at plan
    /// time (depot lane). Its [`compat::Effective::status_line`] goes into
    /// the confirmation; the build bakes the L3 fields, setup adds L4.
    pub compat: Option<compat::Effective>,
}

/// Conversion inputs (CLI flags, design 10 §1).
#[derive(Debug, Clone, Default)]
pub struct MacAppOptions {
    /// Offline installer lane input (design 10). Exactly one of
    /// `installer` / `game_tree` is set (design 15 D2).
    pub installer: Option<PathBuf>,
    /// Depot lane input: an already-materialized game tree (design 15).
    pub game_tree: Option<PathBuf>,
    pub name: Option<String>,
    pub mode: RuntimeMode,
    pub runtime_path: Option<PathBuf>,
    /// `--runtime-version`: pin a catalog release tag (catalog mode only).
    pub runtime_version: Option<String>,
    pub out_dir: PathBuf,
    /// Overwrite an existing bundle (CLI `--yes`).
    pub overwrite: bool,
    /// Lutris recipe selection (design 11). Default `None`; only `Auto`
    /// shows the picker (#76).
    pub recipe: RecipeChoice,
    /// Show the runtime menu on an interactive run (`--runtime` without a
    /// value, or `--interactive`; #76). Off: the default ladder picks.
    pub runtime_menu: bool,
    /// Lutris API base override (tests pin a wiremock server; the CLI never
    /// sets it).
    pub lutris_base: Option<String>,
    /// `--renderer` (`--ddraw-wrapper` / `--no-ddraw-wrapper` are aliases).
    pub renderer: RendererChoice,
    /// `--portable` (#84): put the runtime, the renderer, the verb files and
    /// the game inside the `.app`, for another Mac; its launcher creates the
    /// prefix there. Can't be retargeted in place.
    pub portable: bool,
    /// The path gogo was invoked as, recorded in the bundle for the
    /// launcher (design 16 decision 2). `None` = the current executable.
    pub gogo_path: Option<PathBuf>,
    /// The checked `library.dir` (design 18 §6.1). `None`: `games/`. A
    /// portable build ignores it: its prefix is made on the Mac it runs on.
    pub library: Option<launch::Library>,
}

/// `--recipe auto|none|<installer-slug>|<script-file>` (design 11 §1).
#[derive(Debug, Clone, Default, PartialEq)]
pub enum RecipeChoice {
    /// Live search + rank; the user picks via the injected prompt renderer
    /// (design 11 §1, design 12 §9), headless runs take the ranked best.
    Auto,
    /// No recipe lookup — the default (#76): recipes are a human hint.
    #[default]
    None,
    /// A pinned Lutris installer slug.
    Slug(String),
    /// A downloaded script JSON (`/api/installers/<slug>?format=json`).
    File(PathBuf),
}

impl RecipeChoice {
    /// Parse the CLI string: keywords, paths, or a bare installer slug.
    pub fn parse(s: &str) -> RecipeChoice {
        match s {
            "auto" => RecipeChoice::Auto,
            "none" => RecipeChoice::None,
            other => {
                let p = Path::new(other);
                if p.exists() || other.ends_with(".json") {
                    RecipeChoice::File(p.to_path_buf())
                } else {
                    RecipeChoice::Slug(other.to_string())
                }
            }
        }
    }
}

/// Bundle title: `--name` verbatim, or derived from the installer stem —
/// `setup_` stripped, separators spaced, first letter capitalized
/// (`setup_heroes3_gold.exe` → `Heroes3 gold`; design 10 §1).
pub fn display_name(installer: &Path, name: Option<&str>) -> String {
    if let Some(n) = name {
        return n.trim().to_string();
    }
    let stem = installer
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "game".to_string());
    let stem = stem.strip_prefix("setup_").unwrap_or(&stem).to_string();
    let stem = strip_version_tail(&stem).to_string();
    let spaced = stem.replace(['_', '-', '.'], " ");
    let spaced = spaced.trim().to_string();
    let mut chars = spaced.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => "Game".to_string(),
    }
}

/// GOG offline installers are `setup_<name>_<version>[_(64bit)][_(<build>)].exe`
/// (older ones end in the version only). Drop that tail, token by token from
/// the end, so the display name (bundle title, Lutris search query, slug) is the
/// product name:
///
/// - `setup_pharaoh_gold_2.1.0.15.exe` → "Pharaoh gold"
/// - `setup_cyberpunk_2077_2.31a_(64bit)_(85116).exe` → "Cyberpunk 2077"
///
/// Stripped tokens: `(64bit)` / `(32bit)`, a parenthesised build number
/// `(85116)`, a dotted version (`2.1.0.15`, `2.31a`), and a revision word
/// right after a version (`1.0.3_hotfix`). A plain number is never a version
/// (it needs a dot), so "Portal 2" and "Cyberpunk 2077" keep theirs.
fn strip_version_tail(stem: &str) -> &str {
    let mut end = stem;
    // One version only: a title can itself end in a dotted number
    // (`heroes_of_might_and_magic_5.5_2.0.0.1`).
    let mut versioned = false;
    while let Some(pos) = end.rfind('_') {
        let tail = &end[pos + 1..];
        let before = &end[..pos];
        let version = !versioned && is_dotted_version(tail);
        let revision = !versioned
            && is_revision_word(tail)
            && before.rsplit('_').next().is_some_and(is_dotted_version);
        if is_bitness(tail) || is_build_number(tail) || version || revision {
            versioned |= version;
            end = before;
        } else {
            break;
        }
    }
    end
}

/// `(64bit)` / `(32bit)`.
fn is_bitness(t: &str) -> bool {
    t.strip_prefix('(')
        .and_then(|t| t.strip_suffix("bit)"))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// `(85116)`.
fn is_build_number(t: &str) -> bool {
    t.strip_prefix('(')
        .and_then(|t| t.strip_suffix(')'))
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Two or more dot-separated parts, each starting with a digit and made of
/// alphanumerics: `2.1.0.15`, `2.31a`, `1.0.3b`. A plain `2077` is not one.
fn is_dotted_version(t: &str) -> bool {
    let parts: Vec<&str> = t.split('.').collect();
    parts.len() >= 2
        && parts.iter().all(|p| {
            p.as_bytes().first().is_some_and(u8::is_ascii_digit)
                && p.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

fn is_revision_word(t: &str) -> bool {
    ["hotfix", "patch", "fix", "update", "beta", "rc"]
        .iter()
        .any(|w| t.eq_ignore_ascii_case(w))
}

/// The most bytes in an app's name. A file name has room for 255: the rest is for `.app`
/// and what a rebuild adds (`.old-<time>`, `.gogo-new`).
const NAME_BYTES: usize = 200;

/// `title`, which can be any text, as the name of an app: one plain file name (#1230).
/// Finder shows `:` as `/`, and a path with one can't be in a list of library folders. A
/// name that starts with a dot is hidden.
pub fn safe_name(title: &str) -> String {
    let name: String = title
        .replace(" : ", " - ")
        .replace(": ", " - ")
        .chars()
        .filter_map(|c| match c {
            '/' | ':' => Some('-'),
            c if !crate::fmt::acts(c) => Some(c),
            c => c.is_whitespace().then_some(' '),
        })
        .collect();
    let name = name.trim_start_matches(|c: char| c == '.' || c.is_whitespace());
    let name = name[..name.floor_char_boundary(NAME_BYTES)].trim_end();
    let unseen = |c: char| c.is_whitespace() || matches!(c, '.' | '\u{200c}' | '\u{200d}');
    match name.chars().all(unseen) {
        true => "Game".to_string(),
        false => name.to_string(),
    }
}

/// Slug: lowercase, non-alphanumerics → `-`, collapsed, trimmed (design 10 §5).
/// Drives the bundle identifier and the Windows install dir — deterministic,
/// no spaces.
pub fn slugify(display: &str) -> String {
    let mut slug = String::new();
    for ch in display.chars() {
        if ch.is_ascii_alphanumeric() {
            slug.push(ch.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    slug.trim_matches('-').to_string()
}

/// A recipe selected during planning (design 12 §6 step 2): the fetched
/// installer script plus the context needed to apply it post-install.
#[derive(Debug, Clone)]
pub struct SelectedRecipe {
    pub installer: lutris::LutrisInstaller,
    /// `wine.version` pin (advisory, D6) — feeds the runtime recommendation.
    pub wine_version: Option<String>,
    /// Discovered via live search: the post-install gogid cross-check applies
    /// (design 11 §2). Explicit slugs/files are trusted as pinned.
    pub from_search: bool,
}

/// Ranked recipe candidates for a game name (design 11 §2, shared by
/// `mac-app` auto mode and `gogo recipes list`): search → best game → its
/// `runner: wine` installers, ranked. Nothing is stored.
pub fn recipe_candidates(
    base: Option<&str>,
    display: &str,
) -> Result<Vec<lutris::LutrisInstaller>, MacAppError> {
    let client = lutris::LutrisClient::new(base.unwrap_or(lutris::DEFAULT_BASE))?;
    let discovery = {
        let client = &client;
        async move {
            // Lutris search is strict: "pharaoh gold" answers 0 results
            // while the game is listed as "Pharaoh" (live-verified
            // 2026-10-19). Drop trailing tokens until something answers.
            let mut query = display.to_string();
            let games: Vec<lutris::LutrisGame> = loop {
                let found = client.search(&query).await.unwrap_or_default();
                if !found.is_empty() || !query.contains(' ') {
                    break found;
                }
                query = query
                    .rsplit_once(' ')
                    .map(|(head, _)| head.to_string())
                    .unwrap_or_default();
            };
            let Some(game) = lutris::pick_game(&games, display) else {
                return Ok::<Vec<lutris::LutrisInstaller>, MacAppError>(Vec::new());
            };
            let mut candidates = client.installers_for(&game.slug).await?;
            candidates.retain(|i| i.runner == "wine");
            lutris::rank(&mut candidates);
            Ok(candidates)
        }
    };
    lutris::block_on_detached(discovery)
}

/// Fetch one installer record by slug (live; `gogo recipes show`).
pub fn recipe_by_slug(
    base: Option<&str>,
    slug: &str,
) -> Result<lutris::LutrisInstaller, MacAppError> {
    let client = lutris::LutrisClient::new(base.unwrap_or(lutris::DEFAULT_BASE))?;
    lutris::block_on_detached(client.installer(slug))
}

/// Inspection-only planning context (`gogo recipes show`, design 11 §3):
/// classification is pure — paths are substituted and displayed but never
/// touched — so the nominal root stands in for the not-yet-built bundle.
/// The 1920x1080 stand-in matches `run_recipe_phase`.
pub fn inspection_ctx(script: &serde_json::Value) -> interpret::RecipeCtx {
    let nominal = PathBuf::from("/gogo-recipes-show");
    interpret::RecipeCtx {
        wine: nominal.join("wine"),
        prefix: nominal.join("prefix"),
        install_dir: nominal.join("prefix/drive_c/GOG"),
        bundle: nominal.clone(),
        cache: nominal.join("cache"),
        user: "user".into(),
        width: 1920,
        height: 1080,
        vars: script
            .get("variables")
            .and_then(serde_json::Value::as_object)
            .map(|o| {
                o.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

/// §6 step 2: resolve the recipe choice to a script, or `None`. Auto-mode
/// trouble is never fatal: `RecipeMiss` + recipe-less continuation. Slug/file
/// errors stay fatal — the user pinned them explicitly.
fn select_recipe(
    opts: &MacAppOptions,
    display: &str,
    prompt: Option<&prompt::PromptFn>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<Option<SelectedRecipe>, MacAppError> {
    let client =
        lutris::LutrisClient::new(opts.lutris_base.as_deref().unwrap_or(lutris::DEFAULT_BASE))?;
    let (inst, from_search) = match &opts.recipe {
        RecipeChoice::None => return Ok(None),
        RecipeChoice::Slug(slug) => (lutris::block_on_detached(client.installer(slug))?, false),
        RecipeChoice::File(path) => (parse_script_file(path)?, false),
        RecipeChoice::Auto => {
            // Pre-install search by display name (§6): pick the best game,
            // list its installers, rank, select. The authoritative gogid
            // cross-check runs post-install and downgrades wrong picks.
            match recipe_candidates(opts.lutris_base.as_deref(), display) {
                Ok(candidates) if candidates.is_empty() => {
                    emit(&ProgressEvent::RecipeMiss {
                        key: display.to_string(),
                    });
                    return Ok(None);
                }
                Ok(candidates) => {
                    // §1 (amended 2026-10-23, #76): `auto` is opt-in, and
                    // then the picker always shows interactively, single
                    // candidate included ("none" is always offered);
                    // headless runs take the ranked best.
                    if let Some(p) = prompt {
                        match choose_recipe(&candidates, display, p)? {
                            Some(RecipePick::Installer(inst)) => (inst, true),
                            Some(RecipePick::Choice(RecipeChoice::None)) => return Ok(None),
                            Some(RecipePick::Choice(RecipeChoice::Slug(slug))) => {
                                (lutris::block_on_detached(client.installer(&slug))?, false)
                            }
                            Some(RecipePick::Choice(RecipeChoice::File(path))) => {
                                (parse_script_file(&path)?, false)
                            }
                            Some(RecipePick::Choice(RecipeChoice::Auto)) => {
                                unreachable!("resolved by choose_recipe")
                            }
                            None => return Ok(None),
                        }
                    } else {
                        (
                            candidates
                                .into_iter()
                                .next()
                                .ok_or_else(|| MacAppError::Recipe("no candidates".into()))?,
                            true,
                        )
                    }
                }
                Err(e) => {
                    emit(&ProgressEvent::RecipeMiss { key: e.to_string() });
                    return Ok(None);
                }
            }
        }
    };

    let wine_version = lutris::wine_version(&inst.script);
    emit(&ProgressEvent::RecipeResolved {
        installer_slug: inst.slug.clone(),
        version: inst.version.clone(),
        author: inst.author.clone(),
    });
    Ok(Some(SelectedRecipe {
        installer: inst,
        wine_version,
        from_search,
    }))
}

/// A recipe-picker outcome: a ranked candidate, or a choice derived from
/// free text (§9: slug first, then local script path).
enum RecipePick {
    Installer(lutris::LutrisInstaller),
    Choice(RecipeChoice),
}

/// §9 recipe picker: FuzzySelect over the ranked candidates with trailing
/// custom/none entries. Cancel (renderer `None`) opts out of the recipe.
fn choose_recipe(
    candidates: &[lutris::LutrisInstaller],
    display: &str,
    prompt: &prompt::PromptFn,
) -> Result<Option<RecipePick>, MacAppError> {
    use prompt::{PromptAnswer, PromptKind, PromptSpec};
    let spec = PromptSpec {
        kind: PromptKind::Fuzzy,
        title: format!("apply a Lutris recipe for \u{201c}{display}\u{201d}?"),
        items: candidates
            .iter()
            .map(|c| {
                format!(
                    "{} — {} ({}, updated {})",
                    c.slug, c.version, c.author, c.updated_at
                )
            })
            .collect(),
        allow_other: true,
        allow_none: true,
        default: 0,
    };
    let Some(answer) = prompt(&spec) else {
        return Ok(None);
    };
    let pick = match answer {
        PromptAnswer::Index(i) => candidates.get(i).cloned().map(RecipePick::Installer),
        PromptAnswer::NoneSelected | PromptAnswer::Confirmed(_) => None,
        PromptAnswer::Other(text) => {
            let t = text.trim();
            if t.is_empty() {
                None
            } else {
                // Free text: a Lutris installer slug first, then a local
                // script file path (§9).
                let p = Path::new(t);
                Some(RecipePick::Choice(if p.exists() || t.ends_with(".json") {
                    RecipeChoice::File(p.to_path_buf())
                } else {
                    RecipeChoice::Slug(t.to_string())
                }))
            }
        }
    };
    Ok(pick)
}

/// Parse a downloaded script JSON into a record (the `--recipe <file>` lane).
/// Parse a local script JSON into an installer record (`recipes show <file>`
/// and `--recipe <file>`): slug from the file stem, pinned semantics.
pub fn parse_script_file(path: &Path) -> Result<lutris::LutrisInstaller, MacAppError> {
    let v: serde_json::Value = serde_json::from_str(
        &std::fs::read_to_string(path)
            .map_err(|e| MacAppError::Recipe(format!("script {}: {e}", path.display())))?,
    )
    .map_err(|e| MacAppError::Recipe(format!("script parse: {e}")))?;
    Ok(lutris::LutrisInstaller {
        slug: path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default(),
        game_slug: String::new(),
        name: String::new(),
        version: "local file".into(),
        runner: "wine".into(),
        author: "local file".into(),
        updated_at: String::new(),
        gogid: None,
        script: v,
    })
}

/// A catalog lane hit: the manifest entry plus whether it was downloaded
/// just now (false = satisfied from the store cache).
fn catalog_lane(
    id: &str,
    version: Option<&str>,
    consent: bool,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<(store::ManifestEntry, bool), MacAppError> {
    if let Some((m, _)) = store::installed(id, version) {
        return Ok((m, false));
    }
    let entry = catalog::find(id).ok_or_else(|| MacAppError::RuntimeNotFound {
        tried: format!("unknown catalog id '{id}' (see `gogo runtimes list`)"),
    })?;
    let http = catalog::http_client()?;
    let m = lutris::block_on_detached(store::install(
        entry,
        version,
        &http,
        catalog::GITHUB_API,
        consent,
        emit,
    ))?;
    Ok((m, true))
}

/// §6 step 3 + §5: runtime resolution. Explicit flags win (D2 precedence);
/// `auto` prefers cached runtimes (the recipe recommendation first, then the
/// default track, `winecx`), then downloads the recommendation into the store
/// (network exception D8). A host wine (brew, GPTK) is never picked
/// implicitly (#125): only by flag or from the menu. Not in runtime.rs: this needs the catalog +
/// store (network), and runtime.rs stays pure fs/exec.
fn resolve_runtime(
    opts: &MacAppOptions,
    recipe: Option<&SelectedRecipe>,
    pin: Option<&str>,
    prompt: Option<&prompt::PromptFn>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<(runtime::Runtime, Option<(String, String)>), MacAppError> {
    if let RuntimeMode::Catalog(id) = &opts.mode {
        let (m, downloaded) = catalog_lane(id, opts.runtime_version.as_deref(), false, emit)?;
        let rt = runtime::from_store(&m)?;
        return Ok((rt, downloaded.then(|| (m.id.clone(), m.version.clone()))));
    }
    if opts.mode != RuntimeMode::Auto || opts.runtime_path.is_some() {
        // Flag precedence (D2): brew/gptk/path resolve exactly as before.
        let rt = runtime::resolve(&runtime::RuntimeOptions {
            mode: opts.mode.clone(),
            runtime_path: opts.runtime_path.clone(),
            version: opts.runtime_version.clone(),
        })?;
        return Ok((rt, None));
    }

    // `auto` (§5 ladder): cached(compat pin) → cached(recipe-recommended) →
    // cached(default) → download the pin, else the recommendation.
    // An L3 `runtime` (#74) is a store ref `<id>[/<ver>]`; headless, a pin
    // that isn't cached is downloaded rather than passed over.
    let pin = pin.map(|r| r.split_once('/').map_or((r, None), |(i, v)| (i, Some(v))));
    if let Some((id, ver)) = pin {
        match store::installed(id, ver) {
            Some((m, _)) => {
                if let Ok(rt) = runtime::from_store(&m)
                    && prompt.is_none()
                {
                    return Ok((rt, None));
                }
            }
            None if prompt.is_none() => {
                let (m, downloaded) = catalog_lane(id, ver, false, emit)?;
                let rt = runtime::from_store(&m)?;
                return Ok((rt, downloaded.then(|| (m.id.clone(), m.version.clone()))));
            }
            None => emit(&ProgressEvent::Warn {
                message: format!(
                    "the compat DB asks for runtime {id}{} (not installed): pick it in \
                     the menu to download it",
                    ver.map(|v| format!(" {v}")).unwrap_or_default()
                ),
            }),
        }
    }
    let rec = recipe
        .and_then(|r| r.wine_version.as_deref())
        .map(|v| catalog::recommend_for_wine(Some(v)));
    if let Some(notice) = rec.as_ref().and_then(|r| r.notice) {
        emit(&ProgressEvent::Warn {
            message: format!("recipe wine pin: {notice}"),
        });
    }
    let mut lanes: Vec<(&str, Option<&str>)> = pin.into_iter().collect();
    if let Some(r) = &rec {
        lanes.push((r.id, None));
    }
    lanes.push((catalog::DEFAULT_RUNTIME, None));
    // §5 (amended 2026-10-23, #76): the ladder's pick is the runtime unless
    // the menu was asked for; then the menu lists every option (cached,
    // locally installed, downloadable) with the easy pick preselected.
    let mut easy: Option<(runtime::Runtime, String)> = None;
    'ladder: for (id, ver) in lanes {
        if let Some((m, _)) = store::installed(id, ver) {
            match runtime::from_store(&m) {
                Ok(rt) => {
                    easy = Some((rt, format!("{}@{}", m.id, m.version)));
                    break 'ladder;
                }
                Err(e) => emit(&ProgressEvent::Warn {
                    message: format!("cached {id} unusable: {e} — trying next source"),
                }),
            }
        }
    }
    if let Some(prompt) = prompt {
        return choose_runtime(prompt, easy, emit);
    }
    if let Some((rt, _)) = easy {
        return Ok((rt, None));
    }
    let id = rec
        .as_ref()
        .map(|r| r.id)
        .unwrap_or(catalog::DEFAULT_RUNTIME);
    let (m, downloaded) = catalog_lane(id, None, false, emit)?;
    let rt = runtime::from_store(&m)?;
    Ok((rt, downloaded.then(|| (m.id.clone(), m.version.clone()))))
}

/// The §5 runtime menu — opt-in (`--runtime` without a value or
/// `--interactive`, #76): every option is listed, cached flavors first (✓ cached),
/// locally installed lanes (brew / GPTK) with their probed version,
/// downloadable flavors with arch tags, GPTK downloads behind the D9
/// consent gate (Apple Silicon hosts only), a custom path lane with
/// re-prompt on invalid input (§9), and cancel. The ladder's pick arrives
/// as `easy` and is preselected (spec.default + "· easy" marker).
fn choose_runtime(
    prompt: &prompt::PromptFn,
    easy: Option<(runtime::Runtime, String)>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<(runtime::Runtime, Option<(String, String)>), MacAppError> {
    use prompt::{PromptAnswer, PromptKind, PromptSpec};

    let cancelled = || MacAppError::RuntimeNotFound {
        tried: "runtime selection cancelled".into(),
    };
    let rosetta_missing = host_arch() == catalog::HostArch::AppleSilicon { rosetta: false };

    // Lanes: cached flavors, then locally installed (brew, GPTK), then
    // downloadable ones in catalog order.
    let manifest = store::load_manifest();
    let mut lanes: Vec<MenuLane> = Vec::new();
    for entry in catalog::entries() {
        if !matches!(entry.kind, catalog::Kind::Wine) {
            continue;
        }
        let selectable = matches!(entry.status, catalog::Status::Available)
            || (matches!(entry.status, catalog::Status::ConsentRequired)
                && cfg!(target_arch = "aarch64"));
        if !selectable {
            continue;
        }
        // A derived runtime (`<ver>+<renderer>-<rver>`) is setup's, not a choice.
        if let Some(m) = manifest
            .iter()
            .find(|m| m.id == entry.id && !store::is_derived(&m.version))
            .cloned()
        {
            lanes.push(MenuLane::Cached(entry, m));
        } else {
            lanes.push(MenuLane::Fresh(entry));
        }
    }
    // Locally installed lanes (brew, GPTK), each probed here and listed only
    // when actually present; never the preselected pick (#125).
    let mut local = |key: &str, probed: Option<runtime::Runtime>| {
        if let Some(rt) = probed {
            lanes.push(MenuLane::Local {
                label: format!("{key} {} (installed)", rt.version),
                key: key.to_string(),
                rt,
            });
        }
    };
    local(
        "brew",
        runtime::resolve(&runtime::RuntimeOptions {
            mode: RuntimeMode::Brew,
            ..Default::default()
        })
        .ok(),
    );
    local(
        "gptk",
        runtime::resolve(&runtime::RuntimeOptions {
            mode: RuntimeMode::Gptk,
            ..Default::default()
        })
        .ok(),
    );

    // The easy default: the ladder pick if it maps to a lane, else the
    // default-track recommendation.
    let default_idx = match &easy {
        Some((_, key)) => lanes.iter().position(|l| match (l, key.as_str()) {
            (MenuLane::Cached(_, m), k) => format!("{}@{}", m.id, m.version) == k,
            (MenuLane::Local { key, .. }, k) => key == k,
            _ => false,
        }),
        None => lanes
            .iter()
            .position(|l| matches!(l, MenuLane::Fresh(e) if e.id == catalog::DEFAULT_RUNTIME)),
    }
    .unwrap_or(0);

    let items: Vec<String> = lanes
        .iter()
        .enumerate()
        .map(|(i, lane)| {
            let mut line = match lane {
                MenuLane::Cached(entry, m) => format!("{} {} (✓ cached)", entry.id, m.version),
                MenuLane::Local { label, .. } => label.clone(),
                MenuLane::Fresh(entry) => {
                    let mut line = format!("download {} — {}", entry.id, entry.arch_label());
                    if entry.id == catalog::DEFAULT_RUNTIME {
                        line.push_str(" · recommended");
                    }
                    if rosetta_missing && entry.needs_rosetta() {
                        line.push_str(" — Rosetta missing: softwareupdate --install-rosetta");
                    }
                    if matches!(entry.status, catalog::Status::ConsentRequired) {
                        line.push_str(" (Apple EULA consent)");
                    }
                    line
                }
            };
            if i == default_idx {
                line.push_str(" · easy");
            }
            line
        })
        .collect();

    let spec = PromptSpec {
        kind: PromptKind::Select,
        title: "which wine runtime? (the · easy entry is gogo's default pick)".into(),
        items,
        // "other…" = a custom runtime path (directory containing bin/wine).
        allow_other: true,
        allow_none: false,
        default: default_idx,
    };
    let Some(answer) = prompt(&spec) else {
        return Err(cancelled());
    };
    match answer {
        PromptAnswer::Index(i) => match lanes.get(i) {
            Some(MenuLane::Cached(_, m)) => {
                let rt = runtime::from_store(m)?;
                Ok((rt, None))
            }
            Some(MenuLane::Local { rt, .. }) => Ok((rt.clone(), None)),
            Some(MenuLane::Fresh(entry)) => {
                // D9: GPTK downloads only on explicit consent with the EULA
                // notice in front of the user.
                let consented = if matches!(entry.status, catalog::Status::ConsentRequired) {
                    let consent = prompt(&PromptSpec {
                        kind: PromptKind::Confirm { default: false },
                        title: format!(
                            "{} is covered by Apple's evaluation EULA; gogo downloads it into \
                             your local runtime store and never redistributes it inside bundles. \
                             Download it now?",
                            entry.id
                        ),
                        items: vec![],
                        allow_other: false,
                        allow_none: false,
                        default: 0,
                    });
                    matches!(consent, Some(PromptAnswer::Confirmed(true)))
                } else {
                    true
                };
                if !consented {
                    return Err(cancelled());
                }
                let (m, downloaded) = catalog_lane(entry.id, None, consented, emit)?;
                let rt = runtime::from_store(&m)?;
                Ok((rt, downloaded.then(|| (m.id.clone(), m.version.clone()))))
            }
            None => Err(cancelled()),
        },
        PromptAnswer::Other(text) => {
            // Custom path with re-prompt on invalid input (§9), max 3 tries.
            let mut path = text.trim().to_string();
            for attempt in 0..3 {
                match runtime::resolve(&runtime::RuntimeOptions {
                    mode: RuntimeMode::Path,
                    runtime_path: Some(PathBuf::from(&path)),
                    ..Default::default()
                }) {
                    Ok(rt) => return Ok((rt, None)),
                    Err(e) if attempt < 2 => {
                        let again = prompt(&PromptSpec {
                            kind: PromptKind::Input,
                            title: format!(
                                "invalid runtime path ({e}) — directory containing bin/wine:"
                            ),
                            items: vec![],
                            allow_other: true,
                            allow_none: false,
                            default: 0,
                        });
                        match again {
                            Some(PromptAnswer::Other(t)) if !t.trim().is_empty() => {
                                path = t.trim().to_string();
                            }
                            _ => return Err(cancelled()),
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
            unreachable!("re-prompt loop exits via return")
        }
        PromptAnswer::NoneSelected | PromptAnswer::Confirmed(_) => Err(cancelled()),
    }
}

/// One selectable row of the §5 runtime menu.
enum MenuLane {
    /// A catalog flavor already in the local store.
    Cached(&'static catalog::CatalogEntry, store::ManifestEntry),
    /// A locally installed runtime found by host probe (brew, GPTK).
    Local {
        label: String,
        key: String,
        rt: runtime::Runtime,
    },
    /// A downloadable catalog flavor.
    Fresh(&'static catalog::CatalogEntry),
}

/// This Mac, for [`catalog::runs_on`]: Apple Silicon with or without
/// Rosetta, or anything else (an Intel Mac; Linux, where mac-app refuses
/// anyway).
pub fn host_arch() -> catalog::HostArch {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        catalog::HostArch::AppleSilicon {
            rosetta: rosetta_present(),
        }
    } else {
        catalog::HostArch::Intel
    }
}

/// Rosetta 2 presence (Apple Silicon hosts): best-effort marker files.
fn rosetta_present() -> bool {
    [
        "/Library/Apple/usr/share/rosetta/rosetta",
        "/usr/libexec/rosetta/oahd",
    ]
    .iter()
    .any(|p| Path::new(p).exists())
}

/// Resolve everything up-front: names, runtime (probed), installer (validated),
/// sizes. Emits `RuntimeResolved`. No bundle dirs are created yet.
pub fn plan(
    opts: &MacAppOptions,
    prompt: Option<&prompt::PromptFn>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<MacAppPlan, MacAppError> {
    assert!(
        opts.installer.is_some() ^ opts.game_tree.is_some(),
        "exactly one source: installer or game_tree (design 15 D2)"
    );
    // Design 15 §1: depot display name prefers the goggame info's own name.
    let display = match (opts.game_tree.as_ref(), opts.name.as_deref()) {
        (Some(_), Some(n)) => n.to_string(),
        (Some(tree), None) => safe_name(&info::game_name(tree).unwrap_or_else(|| {
            tree.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default()
        })),
        (None, Some(n)) => display_name(opts.installer.as_ref().unwrap(), Some(n)),
        (None, None) => safe_name(&display_name(opts.installer.as_ref().unwrap(), None)),
    };
    let slug = slugify(&display);
    // #84: refused before anything long runs. Apple's licence keeps
    // D3DMetal and the GPTK out of bundles someone else gets.
    if opts.portable {
        if opts.renderer == RendererChoice::Force(Renderer::D3dMetal) {
            return Err(MacAppError::Portable(portable::D3DMETAL.into()));
        }
        if opts.mode == RuntimeMode::Gptk {
            return Err(MacAppError::Portable(
                "--runtime gptk is Apple's Game Porting Toolkit, which gogo doesn't \
                 redistribute inside bundles; pick another `--runtime` (winecx)"
                    .into(),
            ));
        }
    }

    // §6 step 2: recipe discovery + selection precede the runtime — a wine
    // pin feeds the recommendation (D2: flag > recipe > default). Depot mode
    // skips recipes wholesale (design 15 D6): Lutris scripts are
    // installer-shaped and the tree already is the installed artifact.
    let recipe = if opts.game_tree.is_some() {
        None
    } else {
        select_recipe(opts, &display, prompt, emit)?
    };

    // The game's compat entries (#74): L3 + L4, read before anything long
    // runs, so the status shows before the confirmation.
    let tree_id = opts.game_tree.as_deref().and_then(info::root_game_id);
    let compat = tree_id.as_deref().map(|id| {
        let (eff, warnings) = compat::db_and_user(id);
        for message in warnings {
            emit(&ProgressEvent::Warn { message });
        }
        eff
    });
    // The bundle bakes L3's runtime (flags > L3); L4's is setup's.
    let pin = compat
        .as_ref()
        .and_then(|c| c.runtime.as_ref())
        .filter(|r| r.layer == compat::Layer::Db)
        .map(|r| r.value.clone());

    // §6 step 3: runtime resolution — may download into the store (events).
    // The menu is opt-in (#76); without it the ladder's pick stands.
    let menu = prompt.filter(|_| opts.runtime_menu);
    let runtime_flag =
        opts.mode != RuntimeMode::Auto || opts.runtime_path.is_some() || menu.is_some();
    let (runtime, runtime_downloaded) =
        resolve_runtime(opts, recipe.as_ref(), pin.as_deref(), menu, emit).map_err(|e| {
            // #82: a Rosetta-only runtime on a Mac without Rosetta fails its
            // probe with a dyld "bad CPU type"; say why instead.
            let wanted = match &opts.mode {
                RuntimeMode::Catalog(id) => id.as_str(),
                RuntimeMode::Gptk => "gptk",
                _ => pin.as_deref().unwrap_or(catalog::DEFAULT_RUNTIME),
            };
            match catalog::runs_on(catalog::runtime_arch(wanted), host_arch()) {
                Err(reason) => MacAppError::Arch(format!("{reason} ({e})")),
                Ok(()) => e,
            }
        })?;
    if opts.portable {
        portable::check_runtime(&runtime)?;
    }
    // #82: a forced renderer must be a build for the runtime's arch.
    if let RendererChoice::Force(r) = opts.renderer
        && let Some(entry) = catalog::find(r.id())
    {
        let arch = catalog::runtime_arch(&launch::runtime_ref(&runtime));
        catalog::check_renderer_arch(arch, entry).map_err(MacAppError::Arch)?;
    }
    let kind = runtime.mode.as_str().to_string();
    let wine = runtime.wine.display().to_string();
    emit(&ProgressEvent::RuntimeResolved { kind, path: wine });

    let install = opts
        .installer
        .as_ref()
        .map(|p| installer::plan(p))
        .transpose()?;
    let game_tree_bytes = match &opts.game_tree {
        Some(tree) => dir_size(tree)?,
        None => 0,
    };

    let mut bundle = bundle::layout(&opts.out_dir, &display);
    // Design 16: the prefix and game files live in the state dir, never in
    // the bundle. A portable build (#84) leaves the builder's state dir
    // alone: it stages next to the bundle, and the prefix it ends up using
    // is created by its launcher on the Mac it runs on.
    let (state, gogid) = if opts.portable {
        // Absolute: Wine refuses a relative WINEPREFIX (`--out target/x`).
        let staging = launch::absolute(&opts.out_dir)
            .join(format!(".{slug}.portable-{}", std::process::id()));
        (launch::GameDirs::at(staging), tree_id.clone())
    } else if let Some(tree) = &opts.game_tree {
        let id = tree_id
            .clone()
            .ok_or_else(|| MacAppError::EntryPointNotFound { dir: tree.clone() })?;
        let dirs = launch::GameDirs::for_build(&id, opts.library.as_ref())?;
        if let Some(message) = launch::stays_note(&dirs, opts.library.as_ref()) {
            emit(&ProgressEvent::Warn { message });
        }
        (dirs, Some(id))
    } else {
        let staging = launch::staging_root(opts.library.as_ref(), &slug);
        (launch::GameDirs::at(staging), None)
    };
    bundle.prefix = state.prefix.clone();
    // `--yes`: execute() replaces it once the new one is ready (#1220). Without it
    // execute() refuses, so there is nothing to ask about.
    let replaces = bundle.root.exists();
    let prompt = prompt.filter(|_| !replaces || opts.overwrite);
    // An installer build knows its game only after installing, and says it then.
    if !opts.portable
        && let Some(message) = gogid
            .as_deref()
            .and_then(|id| place::left_alone(id, &bundle.root))
    {
        emit(&ProgressEvent::Warn { message });
    }

    let runtime_bytes = if opts.portable {
        dir_size(&runtime.root)?
    } else {
        0
    };
    let estimated_bytes = runtime_bytes
        + match (&install, &opts.game_tree) {
            (Some(install), _) => {
                file_size(&install.installer)?
                    + install
                        .bin_parts
                        .iter()
                        .filter_map(|p| file_size(p).ok())
                        .sum::<u64>()
            }
            (None, Some(_)) => game_tree_bytes,
            (None, None) => unreachable!("asserted above"),
        };

    // One import scan (#63) feeds both L1 fields of the depot lane: the
    // renderer (#70) and the winetricks verbs (#72). The tree is the
    // installed game, so both show up in the confirmation summary.
    let scan = opts.game_tree.as_ref().map(|tree| pe::scan(tree));
    let auto_verbs = scan.as_ref().map(|scan| auto_verbs(scan, emit));
    // The installer lane scans only after installing, with no terminal:
    // an explicit `--renderer d3dmetal` gets its consent question now (#71).
    if opts.game_tree.is_none() && opts.renderer == RendererChoice::Force(Renderer::D3dMetal) {
        d3dmetal::ensure("--renderer d3dmetal was asked for", prompt, emit);
    }
    let renderer = opts
        .game_tree
        .as_ref()
        .zip(scan.as_ref())
        .map(|(tree, scan)| {
            // D3DMetal consent (#71) is asked here, once, on a terminal.
            // Never for a portable bundle, which can't carry it.
            let gogid = info::root_game_id(tree);
            let d3dmetal = !opts.portable
                && renderer::ask_d3dmetal(gogid.as_deref(), scan, opts.renderer, prompt, emit);
            let sel = renderer::select(
                gogid.as_deref(),
                renderer::pick_with(scan, d3dmetal),
                opts.renderer,
            );
            emit_selection(&sel, emit);
            sel
        });

    Ok(MacAppPlan {
        auto_verbs,
        compat,
        bundle_path: bundle.root.clone(),
        replaces,
        overwrite: opts.overwrite,
        replace_any: false,
        display,
        slug,
        runtime,
        installer: install,
        game_tree: opts.game_tree.clone(),
        game_tree_bytes,
        estimated_bytes,
        recipe,
        runtime_downloaded,
        runtime_flag,
        lutris_base: opts.lutris_base.clone(),
        renderer_choice: opts.renderer,
        renderer,
        bundle,
        state,
        library: opts.library.clone(),
        portable: opts.portable,
        gogid,
        gogo_path: opts
            .gogo_path
            .as_deref()
            .map(launch::absolute)
            .or_else(|| std::env::current_exe().ok())
            .unwrap_or_else(|| PathBuf::from("gogo")),
    })
}

/// L1 verbs from an import scan; a tree the scan couldn't read gets none
/// (with a warning), since verbs are an improvement, not a requirement.
fn auto_verbs(
    scan: &Result<pe::PeScan, pe::ScanError>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Vec<verbs::AutoVerb> {
    match scan {
        Ok(scan) => verbs::for_scan(scan),
        Err(e) => {
            emit(&ProgressEvent::Warn {
                message: format!("import scan failed ({e}); no automatic winetricks verbs"),
            });
            Vec::new()
        }
    }
}

/// Report a renderer selection: the event, plus its warnings.
fn emit_selection(sel: &renderer::Selection, emit: &mut dyn FnMut(&ProgressEvent)) {
    emit(&ProgressEvent::RendererSelected {
        renderer: sel.renderer.value.clone(),
        layer: sel.renderer.layer.describe().to_string(),
        reason: sel.reason.clone(),
    });
    for message in &sel.warnings {
        emit(&ProgressEvent::Warn {
            message: message.clone(),
        });
    }
}

/// Write the `HKLM\Software\GOG.com\Games\<id>` key (32-bit view) that GOG
/// installers create and GOG support installers check as a prerequisite
/// (design 15 D3 amendment: fresh depot prefixes lack it, so the support
/// installer "fails to initialize" — live finding 2026-10-20, exit 1 under
/// both GPTK and wine-staging). Values mirror the offline installer's output.
fn write_gog_game_key(
    bundled_wine: &Path,
    prefix: &Path,
    id: &str,
    name: &str,
    win_path: &str,
    exe_file: &str,
) -> Result<(), MacAppError> {
    for value in gog_game_key(id, name, win_path, exe_file) {
        interpret::run_in_prefix(
            bundled_wine,
            prefix,
            &value.argv(),
            std::time::Duration::from_secs(60),
        )
        .map_err(|e| MacAppError::Recipe(format!("gog registry: {e}")))?;
    }
    Ok(())
}

/// The values of [`write_gog_game_key`]; a portable bundle (#84) bakes them
/// for the prefix its launcher creates.
pub(crate) fn gog_game_key(
    id: &str,
    name: &str,
    win_path: &str,
    exe_file: &str,
) -> Vec<launch::RegValue> {
    let key = format!(r"Software\GOG.com\Games\{id}");
    let exe = format!(r"{win_path}\{exe_file}");
    let dll = format!("goggame-{id}.dll");
    let values: [(&str, String); 11] = [
        ("gameID", id.to_string()),
        ("GAMENAME", name.to_string()),
        ("PATH", win_path.to_string()),
        ("EXE", exe.clone()),
        ("EXEFILE", exe_file.to_string()),
        ("GOGGAMEDLL", dll),
        ("LAUNCHCOMMAND", format!("{exe} ")),
        ("LAUNCHPARAM", String::new()),
        ("SAVEGAMEFOLDER", format!(r"{win_path}\")),
        ("DEPENDSON", String::new()),
        ("DLC", String::new()),
    ];
    values
        .into_iter()
        .map(|(value, data)| launch::RegValue {
            key: format!(r"HKLM\{key}"),
            name: Some(value.to_string()),
            kind: "REG_SZ".to_string(),
            data,
            wow32: true,
        })
        .collect()
}

/// The depot cache's GOG support installer (`gog-support/**/galaxy_*.exe`,
/// sibling of the install tree): writes the config/registry side artifacts
/// the game exe needs at startup (design 15 D3, amended 2026-10-20 — live
/// finding: `Pharaoh.ini`'s `CDDrive` hint; without it the exe stalls in its
/// CD check: black screen, no audio, no crash).
pub fn locate_support_installer(tree: &Path) -> Option<PathBuf> {
    let support_root = tree.parent()?.join("gog-support");
    fn walk(dir: &Path, out: &mut Option<PathBuf>) {
        if out.is_some() {
            return;
        }
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                walk(&path, out);
            } else if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                let lower = name.to_ascii_lowercase();
                if lower.starts_with("galaxy") && lower.ends_with(".exe") {
                    *out = Some(path);
                    return;
                }
            }
        }
    }
    let mut found = None;
    walk(&support_root, &mut found);
    found
}

/// The depot cache's GOG support overlays: `gog-support/<id>/<id>/app/`
/// (sibling of the install tree, one per product id that carries one),
/// files Galaxy merges into the install dir (design 15 §3, docs/19 §1 item
/// 4: Carmageddon TDR 2000 aborts at `File.cpp:73` without the overlay's
/// `ASSETS/options.txt`). Sorted for a stable merge order.
pub fn locate_support_overlays(tree: &Path) -> Vec<PathBuf> {
    let Some(support_root) = tree.parent().map(|p| p.join("gog-support")) else {
        return Vec::new();
    };
    let subdirs = |dir: &Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|rd| {
                rd.flatten()
                    .map(|e| e.path())
                    .filter(|p| p.is_dir())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut found: Vec<PathBuf> = subdirs(&support_root)
        .iter()
        .flat_map(|outer| subdirs(outer))
        .map(|inner| inner.join("app"))
        .filter(|app| app.is_dir())
        .collect();
    found.sort();
    found
}

/// `games/<gogid>/install/`: the installer's logs ([`installer::run_silent`],
/// #56), `support/` for the depot lane's GOG support installer.
pub const INSTALL_LOGS: &str = "install";

/// Run the conversion. `codesign` is [`CodesignPolicy::Adhoc`] on macOS hosts,
/// [`CodesignPolicy::Skip`] elsewhere/tests (design 10 §2.7). Emits the §6
/// event sequence. Returns the final bundle size in bytes.
pub fn execute(
    plan: &MacAppPlan,
    codesign: CodesignPolicy,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<u64, MacAppError> {
    let (mut rebuild, staged) = rebuild::Rebuild::start(plan, emit)?;
    let mut out = execute_into(&staged, &mut rebuild, codesign, emit);
    // A portable build has nothing to set up: its app is all there is.
    if out.is_ok()
        && plan.portable
        && let Err(e) = rebuild.place_app(emit)
    {
        out = Err(e);
    }
    match &out {
        Ok(_) => rebuild.finish(emit),
        Err(_) => rebuild.undo(plan, emit),
    }
    // #84: the staging prefix served the build only, whatever happened.
    if plan.portable && plan.state.root.symlink_metadata().is_ok() {
        let _ = installer::stop_wineserver(&plan.runtime, &plan.state.prefix);
        let _ = crate::gog::materialize::remove_tree(&plan.state.root);
        if let Err(MacAppError::InstallerFailed { bundle, .. }) = &mut out {
            *bundle = None;
        }
    }
    out
}

/// Build steps run unix-path installers through `z:`, which the last setup dropped from
/// a prefix that is kept; [`finish_v2`] drops it again.
fn map_disk(prefix: &Path) -> std::io::Result<()> {
    let devices = prefix.join("dosdevices");
    let z = devices.join("z:");
    match z.symlink_metadata() {
        Ok(_) => Ok(()),
        // Linked, it is some other folder.
        Err(_) if !setup::is_real_dir(&devices) => Ok(()),
        Err(_) => std::os::unix::fs::symlink("/", z),
    }
}

/// The warning for a game tree that can't be cloned into a library: another
/// volume means a full copy.
fn copy_note(tree: &Path, root: &Path) -> Option<String> {
    use std::os::unix::fs::MetadataExt as _;
    let near = crate::gog::materialize::existing_ancestor(root)?;
    (std::fs::metadata(tree).ok()?.dev() != std::fs::metadata(near).ok()?.dev()).then(|| {
        format!(
            "{} is on another volume than the library: the game files are copied in full, \
             not cloned",
            tree.display()
        )
    })
}

fn execute_into(
    plan: &MacAppPlan,
    rebuild: &mut rebuild::Rebuild,
    codesign: CodesignPolicy,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<u64, MacAppError> {
    // Design 16: Wine runs from the store and the prefix lives in the state
    // dir (a portable build's staging dir, #84).
    let bundled_wine = plan.runtime.wine.clone();

    emit(&ProgressEvent::PrefixStaged);
    // A rebuild keeps the game's prefix (and the saves in it, decision 6);
    // only `game/` is new.
    if plan.bundle.prefix.is_dir() {
        emit(&ProgressEvent::Warn {
            message: format!(
                "keeping the Wine prefix {}, with the saves in it",
                crate::fmt::visible(&plan.bundle.prefix.to_string_lossy())
            ),
        });
    } else {
        // Design 16 decision 4 (#67): no links into the builder's home.
        setup::create_prefix(&plan.runtime, &plan.bundle.prefix)?;
    }

    // Design 15 D3: the depot lane swaps exactly this step — a tree clone
    // instead of a silent installer run. Layout is identical afterwards
    // (drive_c/GOG/<name>, docs/18 §5).
    let install_dir = if let Some(install) = &plan.installer {
        let win_target = format!("C:\\GOG\\{}", plan.slug);
        emit(&ProgressEvent::InstallStarted);
        let installer_bytes = file_size(&install.installer)?
            + install
                .bin_parts
                .iter()
                .filter_map(|p| file_size(p).ok())
                .sum::<u64>();
        installer::run_silent(
            &plan.runtime,
            install,
            &plan.bundle.prefix,
            &win_target,
            &plan.state.root,
            &plan.state.root.join(INSTALL_LOGS),
        )?;
        // Quiesce the prefix before sealing: a lingering wineserver keeps
        // writing into it (registry flushes, temp cleanup) — which broke
        // `codesign --verify` mid-seal (live finding 2026-10-18, "sealed
        // resource missing").
        installer::stop_wineserver(&plan.runtime, &plan.bundle.prefix)?;
        emit(&ProgressEvent::InstallFinished {
            bytes: installer_bytes,
        });
        plan.bundle.prefix.join("drive_c/GOG").join(&plan.slug)
    } else {
        let tree = plan.game_tree.as_ref().expect("one source asserted");
        let name = tree
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| plan.slug.clone());
        emit(&ProgressEvent::InstallStarted);
        // Design 16 decision 4: `game/` is the clone, reached from the
        // prefix as `C:\GOG\<name>` through a relative symlink.
        let dirs = &plan.state;
        if !plan.portable
            && let Some(id) = &plan.gogid
        {
            launch::record_location(id, &dirs.root)?;
        }
        if !plan.portable
            && launch::in_library(&dirs.root)
            && let Some(note) = copy_note(tree, &dirs.root)
        {
            emit(&ProgressEvent::Warn { message: note });
        }
        // Beside the old files, which stay until the new ones are whole (#1220).
        let new = match plan.portable {
            true => dirs.game.clone(),
            false => rebuild.new_game()?,
        };
        bundle::clone_tree(tree, &new)?;
        // GOG's support overlay (design 15 §3): files Galaxy merges into the
        // install dir, missing from the depot manifest itself.
        let overlays = locate_support_overlays(tree);
        for overlay in &overlays {
            let merged = bundle::merge_overlay(overlay, &new)?;
            if !merged.is_empty() {
                let mut names: Vec<String> = merged
                    .iter()
                    .take(5)
                    .map(|p| p.display().to_string())
                    .collect();
                if merged.len() > names.len() {
                    names.push("…".into());
                }
                emit(&ProgressEvent::Warn {
                    message: format!(
                        "merged GOG support overlay into the game dir: {} file(s) ({})",
                        merged.len(),
                        names.join(", ")
                    ),
                });
            }
        }
        if !plan.portable {
            // Before the files are listed: a gogo that doesn't know it takes it for the
            // build's own, not for the player's.
            if let Some(id) = &plan.gogid {
                let content = build_record::from_tree(id, tree, &new);
                record_build(&new, &content, emit);
            }
            let sources: Vec<PathBuf> = [tree.clone()].into_iter().chain(overlays).collect();
            rebuild.carry_over(&new, &sources)?;
            rebuild.switch_game(&name)?;
        }
        let dst = setup::link_game(dirs, &name)?;
        // D3 amendment (2026-10-20): GOG's support installer writes the
        // startup config + registry into the clone. Fatal when present but
        // failing — without it the game stalls at its first media check.
        let support = locate_support_installer(tree);
        if let Some(support) = &support {
            map_disk(&plan.bundle.prefix)?;
            // Bootstrap the registry prerequisite the support installer checks
            // (the offline lane's main installer normally writes it).
            if let Some(id) = info::gog_game_ids(tree).first() {
                let entry = info::find_entry_point(tree).ok();
                let exe_file = entry
                    .as_ref()
                    .and_then(|e| e.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .unwrap_or_else(|| "game.exe".to_string());
                let win_path = format!("C:\\GOG\\{name}");
                write_gog_game_key(
                    &bundled_wine,
                    &plan.bundle.prefix,
                    id,
                    &name,
                    &win_path,
                    &exe_file,
                )?;
            }
            emit(&ProgressEvent::Warn {
                message: "running GOG support installer into the clone".into(),
            });
            let support_plan = installer::plan(support)?;
            let win_target = format!("C:\\GOG\\{name}");
            // Best-effort (docs/18 §5): this Inno build's InitializeSetup
            // declines even against a fully-synthesized GOG registry key and
            // under two independent wines — the gate is internal GOG script
            // logic. Failing loudly-but-softly keeps self-contained games
            // perfect while flagging the install-config class.
            let logs = plan.state.root.join(INSTALL_LOGS).join("support");
            if installer::run_silent(
                &plan.runtime,
                &support_plan,
                &plan.bundle.prefix,
                &win_target,
                &plan.bundle_path,
                &logs,
            )
            .is_err()
            {
                emit(&ProgressEvent::Warn {
                    message: format!(
                        "GOG support installer declined (install-time config \
                         not written{}) — if the game stalls at launch, \
                         re-run mac-app with the offline installer lane",
                        // A portable build's logs go with its staging dir.
                        match plan.portable {
                            true => String::new(),
                            false => format!("; logs in {}", logs.display()),
                        }
                    ),
                });
            }
        }
        installer::stop_wineserver(&plan.runtime, &plan.bundle.prefix)?;
        if !plan.portable {
            rebuild.after_support(support.is_some())?;
        }
        emit(&ProgressEvent::InstallFinished {
            bytes: plan.game_tree_bytes,
        });
        dst
    };

    // Recipe phase (design 11 §5): live search + selection + steps. A
    // search-discovered recipe is an advisory enhancement — a hard failure
    // after the game installed downgrades to a loud warn + recipe-less
    // continuation instead of aborting into a launcher-less half-bundle
    // (live finding 2026-10-19: "damaged or incomplete" .app). Pinned
    // recipes stay fatal (design 11 §7).
    if plan.recipe.is_some() {
        map_disk(&plan.bundle.prefix)?;
    }
    let pinned = plan.recipe.as_ref().is_some_and(|sel| !sel.from_search);
    let recipe = match run_recipe_phase(plan, &bundled_wine, &install_dir, emit) {
        Ok(outcome) => outcome,
        Err(e) if !pinned => {
            let slug = plan
                .recipe
                .as_ref()
                .map(|sel| sel.installer.slug.clone())
                .unwrap_or_default();
            emit(&ProgressEvent::Warn {
                message: format!(
                    "recipe {slug} failed: {e} — continuing without it \
                     (game installed, community patches not applied)"
                ),
            });
            None
        }
        Err(e) => return Err(e),
    };
    let entry = match &recipe {
        Some(outcome) if outcome.exe.is_some() => outcome.exe.clone().unwrap(),
        _ => info::find_entry_point(&install_dir)?,
    };
    // An L3 `exe` (#74) replaces both: it records what was seen to run. The
    // installer lane learns the game's id only now.
    let db = plan
        .gogid
        .clone()
        .or_else(|| info::root_game_id(&install_dir))
        .map(|id| compat::db_entry(&id).entry)
        .unwrap_or_default();
    let entry = match &db.exe {
        Some(exe) => match compat_exe(&plan.bundle.prefix, &install_dir, exe) {
            Some(path) if path.is_file() => path,
            _ => {
                emit(&ProgressEvent::Warn {
                    message: format!(
                        "compat DB exe `{exe}` is not in the game dir; keeping {}",
                        entry.display()
                    ),
                });
                entry
            }
        },
        None => entry,
    };
    let (recipe_env, recipe_args) = recipe
        .as_ref()
        .map(|o| (o.env.clone(), o.args.clone()))
        .unwrap_or_default();

    // The renderer (#70): the depot lane chose it at plan time; the
    // installer lane scans what it just installed, once, for the renderer
    // and the verbs (#72).
    let lane_scan = plan
        .renderer
        .is_none()
        .then(|| pe::scan_exe(&install_dir, &entry));
    let selection = match (&plan.renderer, &lane_scan) {
        (Some(sel), _) => sel.clone(),
        (None, scan) => {
            let scan = scan.as_ref().expect("scanned when not planned");
            // No terminal here: a D3D12 game uses the stored D3DMetal
            // answer; `--renderer d3dmetal` was asked about at plan time.
            // A portable bundle never carries D3DMetal (#84).
            let gogid = info::root_game_id(&install_dir);
            let d3dmetal = !plan.portable
                && renderer::ask_d3dmetal(gogid.as_deref(), scan, plan.renderer_choice, None, emit);
            let sel = renderer::select(
                gogid.as_deref(),
                renderer::pick_with(scan, d3dmetal),
                plan.renderer_choice,
            );
            emit_selection(&sel, emit);
            sel
        }
    };

    // Every renderer is setup's (v2), or the portable tail's: after the
    // recipe phase, so a recipe's own wrapper wins.
    let winetricks_used = recipe.as_ref().is_some_and(|o| o.winetricks_used);
    finish_v2(
        plan,
        rebuild,
        &plan.state,
        &install_dir,
        &entry,
        (&recipe_env, &recipe_args),
        (&selection, lane_scan.as_ref()),
        winetricks_used,
        codesign,
        emit,
    )
}

/// Where a compat `exe` points: a `C:\` path inside the prefix, or a path
/// relative to the game dir (either separator).
fn compat_exe(prefix: &Path, game_dir: &Path, exe: &str) -> Option<PathBuf> {
    if exe.len() >= 3 && exe.as_bytes()[1] == b':' {
        return launch::windows_to_unix(prefix, exe);
    }
    let rel = exe.replace('\\', "/");
    let rel = Path::new(&rel);
    rel.components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
        .then(|| game_dir.join(rel))
}

/// The v2 tail of [`execute`] (design 16): settle the prefix in
/// `games/<gogid>/`, write the launcher bundle (launcher, TOML + mirror,
/// plist, notices; nothing else), sign it and verify it strictly, then run
/// the same setup the launcher runs when the config is stale. A portable
/// build (#84) bakes the same TOML and hands it to [`portable::finish`].
#[allow(clippy::too_many_arguments)]
fn finish_v2(
    plan: &MacAppPlan,
    rebuild: &mut rebuild::Rebuild,
    dirs: &launch::GameDirs,
    install_dir: &Path,
    entry: &Path,
    (recipe_env, recipe_args): (&str, &str),
    (selection, lane_scan): (
        &renderer::Selection,
        Option<&Result<pe::PeScan, pe::ScanError>>,
    ),
    winetricks_used: bool,
    codesign: CodesignPolicy,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<u64, MacAppError> {
    // Build steps ran unix-path installers through z:; nothing needs it now,
    // nor the builder's other volumes (decision 4).
    installer::stop_wineserver(&plan.runtime, &dirs.prefix)?;
    setup::localize(&dirs.prefix)?;

    let exe = launch::unix_to_windows(&dirs.prefix, entry).ok_or_else(|| {
        MacAppError::EntryPointNotFound {
            dir: install_dir.to_path_buf(),
        }
    })?;
    // Every runnable `playTasks` entry, as `[[variant]]`s (#85); computed
    // before the installer lane moves the prefix.
    let tasks: Vec<(launch::Variant, bool)> = info::play_variants(install_dir)
        .into_iter()
        .filter_map(|v| {
            let variant = launch::Variant {
                exe: launch::unix_to_windows(&dirs.prefix, &v.exe)?,
                workdir: launch::unix_to_windows(&dirs.prefix, &v.workdir)?,
                name: v.name,
                args: v.args,
            };
            Some((variant, v.is_primary))
        })
        .collect();
    let gogid = match &plan.gogid {
        Some(id) => id.clone(),
        None => info::root_game_id(install_dir).ok_or_else(|| MacAppError::EntryPointNotFound {
            dir: install_dir.to_path_buf(),
        })?,
    };
    // The build took a while, and an installer has only now named its game.
    if let Err(e) = place::refuse_not_of(plan, &plan.bundle_path, Some(&gogid)) {
        if plan.gogid.is_none() {
            // Its staging dir: nobody has played in it.
            crate::gog::materialize::remove_tree(&dirs.root).ok();
        }
        return Err(e);
    }
    let workdir = exe
        .rsplit_once('\\')
        .map(|(head, _)| head.to_string())
        .unwrap_or_else(|| exe.clone());
    // Renderer overrides (`ddraw=n,b`) are setup's: they follow the
    // effective renderer, so an L4 switch takes them away again. The
    // compat DB's own (#74) are baked, as are its `args` (replacing the
    // recipe's) and `env` (per key over the recipe's); L4 is setup's.
    let db = compat::db_entry(&gogid).entry;
    let dll_overrides = db.dll_overrides;
    // Args: L3's, else the recipe's, else the chosen task's own (`-f`,
    // #85) when the entry point is a `playTasks` exe (the primary first).
    let task_args = tasks
        .iter()
        .filter(|(v, _)| v.exe == exe)
        .min_by_key(|(_, primary)| !primary)
        .map(|(v, _)| v.args.clone())
        .unwrap_or_default();
    let variants = tasks.into_iter().map(|(v, _)| v).collect();
    let args = db.args.unwrap_or_else(|| {
        let recipe: Vec<String> = recipe_args.split_whitespace().map(str::to_string).collect();
        if recipe.is_empty() { task_args } else { recipe }
    });
    let mut env: std::collections::BTreeMap<String, String> = recipe_env
        .split_whitespace()
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect();
    env.extend(db.env);
    let toml = launch::LaunchToml {
        schema: launch::SCHEMA,
        gogid: gogid.clone(),
        title: plan.display.clone(),
        runtime: launch::runtime_ref(&plan.runtime),
        renderer: selection.renderer.value.clone(),
        renderer_flag: false,
        exe,
        workdir,
        args,
        env,
        dll_overrides,
        // L1 only; setup layers L3 and L4 over it (verbs::effective).
        verbs: verbs::names(&plan.auto_verbs.clone().unwrap_or_else(|| match lane_scan {
            Some(scan) => auto_verbs(scan, emit),
            None => auto_verbs(&pe::scan(install_dir), emit),
        })),
        gogo: launch::GogoRef {
            path: plan.gogo_path.clone(),
            state: crate::state::data_root(),
        },
        variants,
        portable: None,
        lane: plan.installer.is_some().then_some(compat::Lane::Installer),
    };
    // #84: everything into the bundle, the effective config baked.
    if plan.portable {
        return portable::finish(
            plan,
            dirs,
            install_dir,
            toml,
            selection,
            winetricks_used,
            codesign,
            emit,
        );
    }
    // Installer lane: the id is known only now; move the staging dir into
    // place. An older prefix for the same game is set aside, never deleted.
    let mut left_alone = None;
    if plan.gogid.is_none() {
        left_alone = place::left_alone(&gogid, &plan.bundle_path);
        let target = launch::GameDirs::for_build(&gogid, plan.library.as_ref())?;
        if let Some(message) = launch::stays_note(&target, plan.library.as_ref()) {
            emit(&ProgressEvent::Warn { message });
        }
        if let Some(install) = &plan.installer {
            let content = build_record::from_installer(&gogid, &install.installer, install_dir);
            record_build(&dirs.prefix, &content, emit);
        }
        rebuild.switch_prefix(&gogid, &target, &dirs.prefix, emit)?;
        // The installer's logs (#56) go along, replacing an older build's.
        let logs = target.root.join(INSTALL_LOGS);
        if dirs.root.join(INSTALL_LOGS).is_dir() {
            crate::gog::materialize::remove_tree(&logs).ok();
            launch::move_tree(&dirs.root.join(INSTALL_LOGS), &logs)?;
        }
        crate::gog::materialize::remove_tree(&dirs.root).ok();
    }
    launch::write_bundle_config(&plan.bundle.resources, &toml)?;
    launch::write_launcher(&plan.bundle.macos, &plan.display)?;
    bundle::write_info_plist(
        &plan.bundle,
        &plan.display,
        &plan.slug,
        plan.runtime.min_macos,
    )?;
    bundle::write_launcher_notices(&plan.bundle, &plan.runtime)?;
    write_renderer_notices(&plan.bundle, selection)?;
    if winetricks_used {
        bundle::write_winetricks_notice(&plan.bundle)?;
    }
    emit(&ProgressEvent::BundleAssembled);

    // Signed last; nothing writes into the bundle after this.
    bundle::strip_detritus(&plan.bundle.root, codesign)?;
    bundle::codesign_and_verify(&plan.bundle.root, codesign, true)?;
    emit(&ProgressEvent::Codesigned);

    rebuild.place_app(emit)?;
    persist_flags(plan, &gogid, selection, rebuild, emit)?;
    let outcome = setup::set_up(&gogid, Some(&plan.bundle_path))?;
    for verb in outcome.notes {
        emit(&ProgressEvent::RecipeStep { verb });
    }
    for message in outcome.warnings.into_iter().chain(left_alone) {
        emit(&ProgressEvent::Warn { message });
    }
    dir_size(&plan.bundle_path)
}

/// Put the record of a build with its files. The game is as good without one.
fn record_build(dir: &Path, content: &Content, emit: &mut dyn FnMut(&ProgressEvent)) {
    if let Err(e) = build_record::write(dir, content) {
        emit(&ProgressEvent::Warn {
            message: format!(
                "couldn't record what the game is built from, so gogo apps show knows less \
                 about it: {e}"
            ),
        });
    }
}

/// Flags > L4 (design 16 decision 5, #110): a build-time `--renderer` /
/// `--runtime` is baked into the bundle, and where the game's L4 file
/// already sets that key (a `--retarget`, "Try next renderer", the user),
/// the flag's value is written there too, or L4 would win at launch. With
/// no L4 value nothing is written. A `--renderer` the D3DMetal gate set
/// aside (#71) is not the flag's layer, so it writes nothing either.
fn persist_flags(
    plan: &MacAppPlan,
    gogid: &str,
    selection: &renderer::Selection,
    rebuild: &mut rebuild::Rebuild,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<(), MacAppError> {
    let l4 = compat::load_user(gogid)?.entry;
    let runtime = launch::runtime_ref(&plan.runtime);
    let mut updates = Vec::new();
    if l4.renderer.is_some()
        && matches!(plan.renderer_choice, RendererChoice::Force(_))
        && selection.renderer.layer == compat::Layer::Flags
    {
        updates.push(("renderer", Some(selection.renderer.value.as_str())));
    }
    if l4.runtime.is_some() && plan.runtime_flag {
        updates.push(("runtime", Some(runtime.as_str())));
    }
    let (text, changes) = compat::plan_user_keys(gogid, &updates)?.unzip();
    rebuild.write_override(text.as_deref())?;
    for c in changes.unwrap_or_default() {
        emit(&ProgressEvent::UserOverrideSet {
            gogid: gogid.to_string(),
            key: c.key,
            old: c.old,
            new: c.new,
            path: compat::user_path(gogid),
        });
    }
    Ok(())
}

fn file_size(p: &Path) -> Result<u64, MacAppError> {
    Ok(std::fs::metadata(p)?.len())
}

pub(crate) fn dir_size(p: &Path) -> Result<u64, MacAppError> {
    let mut total = 0u64;
    if p.is_file() {
        return Ok(std::fs::metadata(p)?.len());
    }
    for entry in std::fs::read_dir(p)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            total += dir_size(&entry.path())?;
        } else {
            total += entry.metadata()?.len();
        }
    }
    Ok(total)
}

/// Launch-config adjustments a recipe applies (design 11 §3.1 `game:`/`system:`).
pub struct RecipeOutcome {
    /// Entry point override — a Windows path translated into the prefix.
    pub exe: Option<PathBuf>,
    /// Extra launcher env (`K=V` pairs, space-joined; values must not contain
    /// spaces — game env flags like `WINEESYNC=1` are the target case).
    pub env: String,
    /// Extra launcher args (word-split by the stub).
    pub args: String,
    /// Whether any recipe verb ran through the winetricks chain (design 12
    /// §8 — drives the bundle's LGPL notice).
    pub winetricks_used: bool,
}

/// The recipe phase (design 11 §5, restructured by design 12 §6): the script
/// was selected at plan time; this applies it post-install — `files:` into a
/// per-run temp working set, then the planned steps. The authoritative gogid
/// cross-check runs here, against the pre-selected script.
fn run_recipe_phase(
    plan: &MacAppPlan,
    bundled_wine: &Path,
    install_dir: &Path,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<Option<RecipeOutcome>, MacAppError> {
    use std::time::Duration;

    let Some(sel) = &plan.recipe else {
        return Ok(None);
    };
    let inst = &sel.installer;

    // Cross-check (design 11 §2, moved post-install by design 12 §6): the
    // pre-selected script's gogid must agree with the installed game's ids.
    // Search-discovered scripts only — explicit slugs/files are trusted as
    // pinned. Mismatch → RecipeMiss warn + recipe-less continuation.
    if sel.from_search {
        let ids = info::gog_game_ids(install_dir);
        if let Some(gogid) = inst
            .gogid
            .as_deref()
            .filter(|g| !ids.is_empty() && !ids.iter().any(|i| i == g))
        {
            emit(&ProgressEvent::RecipeMiss {
                key: format!("gogid {gogid} ≠ installed {}", ids.join(",")),
            });
            return Ok(None);
        }
    }

    let client =
        lutris::LutrisClient::new(plan.lutris_base.as_deref().unwrap_or(lutris::DEFAULT_BASE))?;

    // Per-run temp working set (design 11 §4): removed at the end, whatever
    // the outcome.
    let cache = std::env::temp_dir().join(format!("gogo-recipe-{}", std::process::id()));
    let result = (|| -> Result<RecipeOutcome, MacAppError> {
        // prefix user dir ($USER): first entry of drive_c/users minus Public
        let users = plan.bundle.prefix.join("drive_c/users");
        let user = std::fs::read_dir(&users)
            .ok()
            .and_then(|rd| {
                rd.flatten()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .find(|n| n != "Public" && n != "All Users")
            })
            .unwrap_or_else(|| "gogo".into());

        let ctx = interpret::RecipeCtx {
            wine: bundled_wine.to_path_buf(),
            prefix: plan.bundle.prefix.clone(),
            install_dir: install_dir.to_path_buf(),
            bundle: plan.bundle.root.clone(),
            cache: cache.clone(),
            user,
            width: 1920,
            height: 1080,
            vars: inst
                .script
                .get("variables")
                .and_then(Value::as_object)
                .map(|o| {
                    o.iter()
                        .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_string()))
                        .collect()
                })
                .unwrap_or_default(),
        };

        // files: downloads precede steps (design 11 §3.1)
        for (id, url) in interpret::parse_files(&inst.script) {
            if url.starts_with("N/A:") {
                emit(&ProgressEvent::RecipeSkipped {
                    verb: format!("files:{id}"),
                    reason: "user-provided file (interactive prompt) not supported".into(),
                });
                continue;
            }
            let dst = cache.join(&id);
            let bytes = lutris::block_on_detached(client.download(&url, &dst))
                .map_err(|e| MacAppError::Recipe(format!("files:{id}: {e}")))?;
            emit(&ProgressEvent::RecipeStep {
                verb: format!("files:{id} ({bytes} B)"),
            });
        }

        let script_plan = interpret::plan(&inst.script, &ctx);
        for (_, step) in &script_plan.steps {
            let verb = match step {
                interpret::Step::HarvestInstallerArgs { .. } => "harvest-installer-args",
                interpret::Step::Wineexec { .. } => "wineexec",
                interpret::Step::Winetricks { verbs } => {
                    emit(&ProgressEvent::RecipeStep {
                        verb: format!("winetricks:{}", verbs.join(",")),
                    });
                    continue;
                }
                interpret::Step::Download { .. } => continue,
                interpret::Step::Extract { .. } => "extract",
                interpret::Step::Merge { .. } => "merge",
                interpret::Step::Move { .. } => "move",
                interpret::Step::WriteFile { .. } => "write_file",
                interpret::Step::WriteConfig { .. } => "write_config",
                interpret::Step::Chmodx { .. } => "chmodx",
                interpret::Step::Mkdir { .. } => "mkdir",
                interpret::Step::Registry { .. } => "registry",
                interpret::Step::Launch { .. } => "launch-config",
            };
            emit(&ProgressEvent::RecipeStep { verb: verb.into() });
        }
        for skipped in &script_plan.skipped {
            emit(&ProgressEvent::RecipeSkipped {
                verb: skipped.verb.clone(),
                reason: skipped.reason.clone(),
            });
        }

        let mut run_wine = |argv: &[String]| {
            interpret::run_in_prefix(
                bundled_wine,
                &plan.bundle.prefix,
                argv,
                Duration::from_secs(600),
            )
        };

        // Tracks whether any verb ran through the winetricks chain (notice).
        let mut winetricks_used = false;
        let mut run_winetricks = |verbs: &[String]| -> Result<bool, MacAppError> {
            // Preference chain (design 12 §8): vendored/auto-provisioned →
            // WINETRICKS/PATH override → skip-loud. The bundled wine drives
            // the script; extractor shims are PATH-scoped to this child only.
            let Some(wt) = tools::resolve_or_provision_winetricks(&mut |ev: &ProgressEvent| {
                emit(ev);
            }) else {
                emit(&ProgressEvent::RecipeSkipped {
                    verb: "winetricks".into(),
                    reason: format!(
                        "requires winetricks: {} (auto-provision failed; set WINETRICKS or \
                         `brew install winetricks`)",
                        verbs.join(", ")
                    ),
                });
                return Ok(false);
            };
            let shims_path = tools::path_with_shims()?;
            let mut cmd = runtime::wine_cmd(&wt, bundled_wine);
            cmd.arg("-q")
                .args(verbs)
                .env("WINE", bundled_wine)
                .env("WINEPREFIX", &plan.bundle.prefix)
                .env("PATH", shims_path)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null());
            winetricks_used = true;
            match installer::run_with_timeout(&mut cmd, Duration::from_secs(1800)) {
                Some(s) if s.success() => Ok(true),
                Some(s) => Err(MacAppError::Recipe(format!("winetricks exited {s}"))),
                None => Err(MacAppError::Recipe("winetricks timed out".into())),
            }
        };

        // Hoisted: the outcome is built AFTER the executor runs, so the
        // winetricks-used flag is final (the closure borrow ends with it).
        let exe = script_plan
            .launch_exe
            .as_ref()
            .map(|w| interpret::windows_to_posix(&plan.bundle.prefix, w));
        let env = script_plan
            .launch_env
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(" ");
        let args = script_plan.launch_args.join(" ");

        interpret::Executor {
            ctx: &ctx,
            run_wine: &mut run_wine,
            run_winetricks: &mut run_winetricks,
        }
        .run(&script_plan)?;

        let outcome = RecipeOutcome {
            exe,
            env,
            args,
            winetricks_used,
        };

        Ok(outcome)
    })();

    std::fs::remove_dir_all(&cache).ok();
    result.map(Some)
}

/// The notices of the renderer a bundle runs and of the one it may move to.
fn write_renderer_notices(
    bundle: &Bundle,
    selection: &renderer::Selection,
) -> Result<(), MacAppError> {
    let value = &selection.renderer.value;
    bundle::write_renderer_notice(bundle, value)?;
    // D3DMetal as "Try next renderer" carries Apple's notice too (#71), for the
    // version that writes: the pin, whatever is stored.
    if selection.l1.alternatives.contains(&Renderer::D3dMetal)
        && !value.starts_with(Renderer::D3dMetal.id())
    {
        bundle::write_renderer_notice(bundle, &Renderer::D3dMetal.default_ref())?;
    }
    Ok(())
}

#[cfg(test)]
mod name_tests {
    use super::*;

    fn name(file: &str) -> String {
        display_name(Path::new(file), None)
    }

    #[test]
    fn a_title_becomes_one_plain_file_name() {
        for same in [
            "Game",
            "Portal 2",
            "What? A \"Game\"* <1>",
            "G.U. Vol.1",
            "-X-  Y\\Z",
            "正常なタイトル",
            "Heroes® & Co. – It's",
            "👩\u{200d}🚀 می\u{200c}خواهم",
        ] {
            assert_eq!(safe_name(same), same);
        }
        for (title, name) in [
            ("/tmp/X", "-tmp-X"),
            ("../../X", "-..-X"),
            ("A: B", "A - B"),
            ("A : B:C", "A - B-C"),
            (".X", "X"),
            (" A\nB\u{1b}[31m\u{202e}\0 ", "A B[31m"),
            ("", "Game"),
            (".", "Game"),
            ("..", "Game"),
            ("\u{7}", "Game"),
            ("A\u{200b}B\u{2060}\u{feff}", "AB"),
            ("\u{200d}\u{200c} \u{200d}", "Game"),
            ("\u{200b}", "Game"),
        ] {
            assert_eq!(safe_name(title), name, "{title:?}");
            assert_eq!(safe_name(name), name);
        }
        // Cut between characters, with room for what a rebuild adds.
        let long = safe_name(&"字".repeat(100));
        assert_eq!(long, "字".repeat(66));
        assert!(format!(".{long}.gogo-new.failed-20260102T030405-99.app").len() < 255);
        // The game's folder in the prefix keeps its name.
        assert_eq!(slugify(&safe_name("A: B")), slugify("A: B"));
    }

    #[test]
    fn modern_gog_names_lose_version_bitness_and_build() {
        assert_eq!(
            name("/x/setup_cyberpunk_2077_2.31a_(64bit)_(85116).exe"),
            "Cyberpunk 2077"
        );
        assert_eq!(
            slugify(&name("setup_cyberpunk_2077_2.31a_(64bit)_(85116).exe")),
            "cyberpunk-2077"
        );
        assert_eq!(
            name("setup_some_game_1.2.3_(32bit)_(12345).exe"),
            "Some game"
        );
        assert_eq!(
            name("setup_some_game_1.0.3_hotfix_(64bit).exe"),
            "Some game"
        );
    }

    #[test]
    fn older_names_lose_a_dotted_version_only() {
        assert_eq!(name("setup_pharaoh_gold_2.1.0.15.exe"), "Pharaoh gold");
        assert_eq!(name("setup_heroes3_gold.exe"), "Heroes3 gold");
        assert_eq!(name("setup_old_game_1.0.exe"), "Old game");
    }

    #[test]
    fn titles_ending_in_a_number_keep_it() {
        assert_eq!(name("setup_portal_2_2.1.0.4.exe"), "Portal 2");
        assert_eq!(
            name("setup_heroes_of_might_and_magic_3_2.0.0.16.exe"),
            "Heroes of might and magic 3"
        );
        assert_eq!(name("setup_cyberpunk_2077.exe"), "Cyberpunk 2077");
        assert_eq!(name("setup_fallout_2_(64bit)_(1234).exe"), "Fallout 2");
        assert_eq!(name("setup_game_hotfix.exe"), "Game hotfix");
        // A title ending in a dotted number keeps it: one version goes.
        assert_eq!(
            name("setup_heroes_of_might_and_magic_5.5_2.0.0.1.exe"),
            "Heroes of might and magic 5 5"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
mod pipeline_tests {
    use super::*;

    /// #1188: "Try next renderer" writes the pin, so its notice is the pin's even when
    /// an older D3DMetal is stored. The renderer the game has keeps its own.
    #[test]
    fn the_next_renderers_notice_is_for_the_version_it_moves_to() {
        let _g = crate::test_util::env_lock();
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: env mutation under the env mutex.
        unsafe { std::env::set_var("GOGO_HOME", tmp.path()) };
        renderer::test_store(&["d3dmetal/4.0b3"]);
        let bundle = bundle::layout(tmp.path(), "App");
        bundle::create_layout(&bundle).unwrap();
        let scan = renderer::test_scan(
            pe::GraphicsApi::D3d11,
            pe::Bitness::X86_64,
            &[pe::GraphicsImport::D3d11],
        );
        let l1 = renderer::from_scan(&scan, true);
        assert_eq!(l1.renderer, Renderer::Dxmt);
        let notice = |value: &str| {
            let selection = renderer::Selection {
                renderer: compat::Sourced {
                    value: value.into(),
                    layer: compat::Layer::Db,
                },
                reason: String::new(),
                l1: l1.clone(),
                user: None,
                warnings: vec![],
            };
            write_renderer_notices(&bundle, &selection).unwrap();
            std::fs::read_to_string(bundle.resources.join("LICENSE-d3dmetal.txt")).unwrap()
        };
        let (next, current) = (notice("dxmt/v0.80"), notice("d3dmetal"));
        unsafe { std::env::remove_var("GOGO_HOME") };
        let pin = Renderer::D3dMetal.default_ref().replace('/', " ");
        assert!(next.contains(&format!("runs {pin}, licensed")), "{next}");
        assert!(next.contains("Template-1.0.31.tar.xz"), "{next}");
        assert!(
            current.contains("runs d3dmetal 4.0b3, licensed"),
            "{current}"
        );
    }

    #[test]
    fn display_name_from_installer_stem() {
        assert_eq!(display_name(Path::new("/x/game-v2.exe"), None), "Game v2");
        assert_eq!(
            display_name(Path::new("/x/setup_bejeweled_3_1.0.exe"), None),
            "Bejeweled 3"
        );
        assert_eq!(
            display_name(Path::new("/x/setup_alpha.exe"), Some("  My Name ")),
            "My Name"
        );
    }

    #[test]
    fn slug_rules() {
        assert_eq!(slugify("Heroes3 gold"), "heroes3-gold");
        assert_eq!(slugify("A  B!!"), "a-b");
        assert_eq!(slugify("--Weird--name--"), "weird-name");
        assert_eq!(slugify("Ünïcode"), "n-code"); // non-ASCII folds to a separator
    }
}
