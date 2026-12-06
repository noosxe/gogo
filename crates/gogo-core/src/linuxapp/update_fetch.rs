//! The network side of planning an update (design 21 §11g step 1): the builds
//! list, the target pick, both builds' manifests and the depot lists of what the
//! target drops, put through [`update::plan_update`]. `gogo linux-app update` and
//! the desktop app both plan with it; the network is behind [`Source`], so it runs
//! on made-up builds.

use gog_warp::content_system::types::{Build, Manifest, Platform};

use crate::gog::builds::{self, Listing, ResolveCtx};
use crate::gog::depot::{self, DepotError, DepotOptions, DlcContext};
use crate::gog::dlc::{self, DlcSet};
use crate::gog::dlc_filter::{self, DepotList};
use crate::gog::{build_manifest, catalog, library};

use super::dlc::Game;
use super::update::{self, BuildSide, Planned, Refusal, RefusalKind, UpdatePlan};

/// What planning reads from GOG.
#[allow(async_fn_in_trait)]
pub trait Source {
    /// The game's Windows builds.
    async fn builds(&self, product: u64) -> Result<Listing, DepotError>;

    /// The target build's manifest.
    async fn target_manifest(&self, build: &Build) -> Result<Manifest, DepotError>;

    /// The installed build's manifest, when the game dir doesn't keep it.
    async fn installed_manifest(&self, build: &Build) -> Result<Manifest, DepotError>;

    /// Both builds' depot lists, each of the products and the languages named.
    async fn depots(
        &self,
        old: (&Manifest, &[String]),
        new: (&Manifest, &[String]),
        languages: &[String],
    ) -> (
        Result<Vec<DepotList>, DepotError>,
        Result<Vec<DepotList>, DepotError>,
    );
}

/// [`Source`] over a signed-in session.
pub struct Gog<'a>(pub &'a gog_warp::Core);

impl Source for Gog<'_> {
    async fn builds(&self, product: u64) -> Result<Listing, DepotError> {
        builds::fetch_listing(self.0, product, Platform::Windows, None)
            .await
            .map_err(DepotError::library)
    }

    async fn target_manifest(&self, build: &Build) -> Result<Manifest, DepotError> {
        self.0
            .get_manifest(build)
            .await
            .map_err(DepotError::library)
    }

    async fn installed_manifest(&self, build: &Build) -> Result<Manifest, DepotError> {
        self.target_manifest(build).await
    }

    async fn depots(
        &self,
        old: (&Manifest, &[String]),
        new: (&Manifest, &[String]),
        languages: &[String],
    ) -> (
        Result<Vec<DepotList>, DepotError>,
        Result<Vec<DepotList>, DepotError>,
    ) {
        let http = self.0.reqwest_client();
        (
            dlc_filter::fetch_depots(http, old.0, Some((old.1, languages))).await,
            dlc_filter::fetch_depots(http, new.0, Some((new.1, languages))).await,
        )
    }
}

/// What to plan.
pub struct Wanted<'a> {
    pub title: &'a str,
    /// A build id or version name; `None` is a stopped update's target, else the
    /// newest public build on the game's branch.
    pub build: Option<&'a str>,
    /// Remove a download record another installed build left. A plan that must not
    /// write leaves it: it is then ignored, with a note.
    pub discard_stale: bool,
}

/// What the network said.
#[derive(Debug)]
pub enum Prepared {
    /// The target is the installed build.
    UpToDate(BuildSide),
    Update(Box<UpdatePlan>),
}

/// Why there is no plan.
#[derive(Debug, thiserror::Error)]
pub enum PrepareError {
    #[error(transparent)]
    Refused(#[from] Refusal),
    #[error(transparent)]
    Net(#[from] DepotError),
}

fn side(b: &Build) -> BuildSide {
    BuildSide {
        build_id: b.build_id().clone(),
        version: Some(b.version_name().clone()).filter(|v| !v.trim().is_empty()),
        branch: b.branch().clone(),
        generation: Some(*b.generation()),
    }
}

fn refused(kind: RefusalKind, message: String) -> PrepareError {
    PrepareError::Refused(Refusal {
        kind,
        message,
        usage: kind == RefusalKind::UnknownBuild,
    })
}

/// The plan of `game`'s update. Reads GOG, the game dir and the depot cache; the
/// only write is the listing cache and, with [`Wanted::discard_stale`], a stale
/// record's removal. `note` gets what was discarded.
///
/// The plan's `autosnapshot` is the caller's to set, once it knows the snapshot
/// settings.
pub async fn prepare<S: Source>(
    source: &S,
    game: &Game,
    wanted: &Wanted<'_>,
    note: &mut dyn FnMut(String),
) -> Result<Prepared, PrepareError> {
    let gogid = &game.gogid;
    let title = wanted.title;
    let id: u64 = gogid.parse().unwrap_or(0);
    let language = update::language_of(game);
    let listing = source.builds(id).await?;
    let installed_id = game.content.build_id.clone().unwrap_or_default();
    let installed = listing
        .builds
        .iter()
        .find(|b| *b.build_id() == installed_id);
    // A download record another installed build left (a snapshot rollback since) is
    // stale: discarded, and the update plans afresh.
    if wanted.discard_stale
        && let Some(n) = update::discard_stale(&game.dirs.root, &installed_id)
    {
        note(n);
    }
    let pending = update::read_download(&game.dirs.root).filter(|p| p.from == installed_id);

    // The target: the build asked for, else a stopped update's, else the newest on
    // the game's branch (§11 Q2).
    let target: &Build = match (wanted.build, &pending) {
        (Some(v), _) => builds::pick_for_run(
            &listing,
            v,
            &ResolveCtx {
                title,
                installed: Some(&installed_id),
            },
        )
        .map_err(|e| refused(RefusalKind::UnknownBuild, e.to_string()))?,
        (None, Some(p)) => listing
            .builds
            .iter()
            .find(|b| *b.build_id() == p.to.build_id)
            .ok_or_else(|| {
                refused(
                    RefusalKind::PendingTargetUnlisted,
                    format!(
                        "an update of {gogid} to build {} stopped during its download, and GOG \
                         no longer lists that build; update with a rebuild instead: {}",
                        p.to.build_id,
                        update::rebuild_hint(gogid, "<build>")
                    ),
                )
            })?,
        (None, None) => {
            let branch = game
                .content
                .branch
                .clone()
                .or_else(|| installed.and_then(|b| b.branch().clone()));
            builds::newest_on_branch(&listing.builds, branch.as_deref()).ok_or_else(|| {
                refused(
                    RefusalKind::NoBuild,
                    format!(
                        "GOG lists no public build of {title} on {}",
                        branch.map_or("the default branch".into(), |b| format!("branch {b}"))
                    ),
                )
            })?
        }
    };
    let to = side(target);
    if to.build_id == installed_id {
        return Ok(Prepared::UpToDate(to));
    }
    let target_manifest = source.target_manifest(target).await?;

    // The installed build's manifest: kept in the game dir, else GOG's listing.
    let kept = build_manifest::load(&game.dirs.root).filter(|s| s.build_id == installed_id);
    let (from_generation, from_manifest): (Option<u32>, Option<Manifest>) = match (&kept, installed)
    {
        (Some(s), _) => (Some(s.generation), Some(s.manifest.clone())),
        (None, Some(b)) => (
            Some(*b.generation()),
            if *b.generation() == 2 {
                Some(source.installed_manifest(b).await?)
            } else {
                None
            },
        ),
        (None, None) => (None, None),
    };
    let from_version = installed
        .map(|b| b.version_name().clone())
        .filter(|v| !v.trim().is_empty());
    let same_install_dir = from_manifest
        .as_ref()
        .is_none_or(|m| depot::same_install_dir(m, &target_manifest));
    let target_dlcs: Vec<u64> = dlc::manifest_dlcs(&target_manifest, &language)
        .iter()
        .map(|d| d.id)
        .collect();
    let language_missing = depot::pick_language(&target_manifest, &language, true)
        .err()
        .map(|_| {
            crate::gog::language::of_manifest(&target_manifest)
                .codes()
                .join(", ")
        });
    // An installed build GOG doesn't list (pulled, or on a password branch) has no
    // publish date: only a target published after its manifest was fetched is known
    // to be newer. Any other order counts as a downgrade.
    let downgrade = match installed {
        Some(i) => {
            (target.date_published(), target.build_id()) < (i.date_published(), i.build_id())
        }
        None => kept
            .as_ref()
            .and_then(|s| crate::time::parse(&s.fetched))
            .is_none_or(|fetched| builds::published(target) <= fetched),
    };
    // The installed DLC the target has stay; the others the update takes out (§11h).
    let installed_ids: Vec<String> = game.installed().iter().map(u64::to_string).collect();
    let kept_ids: Vec<String> = installed_ids
        .iter()
        .filter(|d| target_dlcs.iter().any(|t| t.to_string() == **d))
        .cloned()
        .collect();
    let (download_size, disk_size) = target_manifest.install_size(&language, &kept_ids, None);

    // What the target drops, from both builds' depot manifests (§11g step 1): the
    // installed build with every installed DLC, the target with the ones that stay.
    let mut notes = Vec::new();
    let mut dropped = Vec::new();
    let mut lists: Option<(Vec<DepotList>, Vec<DepotList>)> = None;
    if let Some(old) = &from_manifest
        && language_missing.is_none()
        && same_install_dir
    {
        let langs = vec![language.clone()];
        let products = |m: &Manifest, dlcs: &[String]| {
            let mut p = vec![m.product_id()];
            p.extend(dlcs.iter().cloned());
            p
        };
        let (op, np) = (
            products(old, &installed_ids),
            products(&target_manifest, &kept_ids),
        );
        match source
            .depots((old, &op), (&target_manifest, &np), &langs)
            .await
        {
            (Ok(a), Ok(b)) => {
                // Each with what the installed build gives it, to check the copy in
                // the game by before it comes out.
                dropped = depot::dropped_paths(&a, &b)
                    .into_iter()
                    .map(|path| update::DroppedFile {
                        size: a.iter().find_map(|d| d.sizes.get(&path).copied()),
                        md5: a.iter().find_map(|d| d.md5s.get(&path).cloned()),
                        path,
                    })
                    .collect();
                lists = Some((a, b));
            }
            (Err(e), _) | (_, Err(e)) => notes.push(format!(
                "couldn't list the files build {} dropped ({e}); the files the cache switch \
                 deletes are still taken out of the game",
                to.build_id
            )),
        }
    }

    let planned = update::plan_update(update::PlanInput {
        game,
        title,
        to: to.clone(),
        picked: wanted.build.is_some(),
        downgrade,
        from_version,
        from_generation,
        target_dlcs: &target_dlcs,
        language_missing,
        same_install_dir,
        tree_name: target_manifest.install_directory().to_string(),
        dropped,
        notes,
        download_size,
        disk_size,
        manifest: Some((
            to.build_id.clone(),
            *target.generation(),
            target_manifest.clone(),
        )),
        depots: match (&lists, &from_manifest) {
            (Some((from, to)), Some(old)) => Some(update::DepotLists {
                from,
                from_tree: old.install_directory().to_string(),
                to,
            }),
            _ => None,
        },
    })?;
    Ok(match planned {
        Planned::Update(p) => Prepared::Update(p),
        Planned::UpToDate(b) => Prepared::UpToDate(b),
    })
}

/// A newer build a [`check`] found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Newer {
    /// The installed build's id.
    pub from_id: String,
    pub to: BuildSide,
    /// The whole build's, less the DLC it lacks: an upper bound.
    pub download_size: u64,
    /// The build lacks an installed DLC, which an update would take out.
    pub removes_dlc: bool,
}

/// Whether there is a newer public build on the game's branch (or a stopped
/// download to continue), and what an update to it would download and remove. Reads the builds list (which the listing cache
/// keeps) and, for a newer build, its manifest; writes nothing in the game.
pub async fn check<S: Source>(source: &S, game: &Game) -> Result<Option<Newer>, DepotError> {
    let id: u64 = game.gogid.parse().unwrap_or(0);
    let listing = source.builds(id).await?;
    let Some(installed_id) = game.content.build_id.clone() else {
        return Ok(None);
    };
    let installed = listing
        .builds
        .iter()
        .find(|b| *b.build_id() == installed_id);
    let branch = game
        .content
        .branch
        .clone()
        .or_else(|| installed.and_then(|b| b.branch().clone()));
    // A stopped download's target is what an update would get, while GOG lists it.
    let pending = update::read_download(&game.dirs.root)
        .filter(|p| p.from == installed_id)
        .and_then(|p| {
            listing
                .builds
                .iter()
                .find(|b| *b.build_id() == p.to.build_id)
        });
    let Some(newest) =
        pending.or_else(|| builds::newest_on_branch(&listing.builds, branch.as_deref()))
    else {
        return Ok(None);
    };
    if *newest.build_id() == installed_id {
        return Ok(None);
    }
    let manifest = source.target_manifest(newest).await?;
    let language = update::language_of(game);
    let has: Vec<u64> = dlc::manifest_dlcs(&manifest, &language)
        .iter()
        .map(|d| d.id)
        .collect();
    let kept: Vec<String> = game
        .installed()
        .iter()
        .filter(|d| has.contains(d))
        .map(u64::to_string)
        .collect();
    Ok(Some(Newer {
        from_id: installed_id,
        to: side(newest),
        download_size: manifest.install_size(&language, &kept, None).0,
        removes_dlc: kept.len() < game.installed().len(),
    }))
}

/// What `depot::run`'s DLC check needs when DLC stay: the owned set and the
/// catalog's titles, read with the access token `token`.
pub async fn dlc_context(token: &str, product: u64) -> Result<DlcContext, DepotError> {
    // Not gog-warp's client: redirects of these requests stay on GOG's API hosts.
    let http = crate::gog::http_beside_gog_warp().map_err(DepotError::library)?;
    Ok(DlcContext {
        owned: library::owned_ids(&http, token)
            .await
            .map_err(DepotError::library)?,
        catalog_dlcs: catalog::detail(&http, token, product)
            .await
            .map_err(DepotError::library)?
            .expanded_dlcs,
    })
}

/// The cache switch `plan` makes, as `depot::run` takes it. `context` is what its
/// DLC check needs when DLC stay ([`UpdatePlan::keeping`]), else the default.
pub fn depot_options(
    plan: &UpdatePlan,
    context: DlcContext,
    limit: Option<u64>,
    disk_check: bool,
) -> DepotOptions {
    let keeping: Vec<u64> = plan.keeping().iter().map(|d| d.id).collect();
    DepotOptions {
        language: plan.language.clone(),
        language_explicit: false,
        dlcs: if keeping.is_empty() {
            DlcSet::None
        } else {
            DlcSet::Ids(keeping)
        },
        dlc_context: context,
        password: None,
        build: Some(plan.to.build_id.clone()),
        dir: None,
        library: None,
        limit,
        disk_check,
        dry_run: false,
        dropping: plan.removing.iter().map(|d| d.id.to_string()).collect(),
        dropping_paths: plan.dlc_cache_paths.clone(),
    }
}

/// GOG as a test makes it up, with no network: the builds `1.1` (`B2`), `1.0`
/// (`B1`) and `0.9` (`B0`) of one game, none of which carries a DLC.
#[cfg(any(test, feature = "test-util"))]
pub struct MadeUp {
    pub product: String,
    /// The install directory of every build: the tree's name in the depot cache.
    pub tree: String,
    /// The newest build's id; `B1` makes a game on it up to date.
    pub newest: String,
}

#[cfg(any(test, feature = "test-util"))]
impl MadeUp {
    /// Write the made-up builds list into the listing cache under `base`, as
    /// fetching one does.
    pub async fn keep_listing(&self, base: &std::path::Path) -> Result<(), DepotError> {
        let id = self.product.parse().unwrap_or(0);
        let listing = Source::builds(self, id).await?;
        builds::write_cache(
            base,
            Platform::Windows,
            id,
            &listing,
            jiff::Timestamp::now(),
        )?;
        Ok(())
    }

    fn manifest(&self) -> Result<Manifest, DepotError> {
        serde_json::from_value(serde_json::json!({
            "baseProductId": self.product, "installDirectory": self.tree,
            "platform": "windows",
            "products": [{
                "name": self.tree, "productId": self.product,
                "temp_executable": "", "temp_arguments": ""
            }],
            "depots": []
        }))
        .map_err(DepotError::library)
    }
}

#[cfg(any(test, feature = "test-util"))]
impl Source for MadeUp {
    async fn builds(&self, _: u64) -> Result<Listing, DepotError> {
        let all = [
            ("B2", "1.1", "2026-02-01T00:00:00Z"),
            ("B1", "1.0", "2026-01-01T00:00:00Z"),
            ("B0", "0.9", "2025-12-01T00:00:00Z"),
        ];
        let from = all.iter().position(|b| b.0 == self.newest).unwrap_or(0);
        let builds = all[from..]
            .iter()
            .map(|(id, version, date)| {
                serde_json::from_value(serde_json::json!({
                    "build_id": id, "product_id": self.product, "os": "windows",
                    "branch": null, "version_name": version, "tags": [], "public": true,
                    "date_published": date, "generation": 2, "urls": []
                }))
                .map_err(DepotError::library)
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(Listing {
            total_count: builds.len() as u32,
            builds,
            with_password: false,
        })
    }

    async fn target_manifest(&self, _: &Build) -> Result<Manifest, DepotError> {
        self.manifest()
    }

    async fn installed_manifest(&self, _: &Build) -> Result<Manifest, DepotError> {
        self.manifest()
    }

    async fn depots(
        &self,
        _: (&Manifest, &[String]),
        _: (&Manifest, &[String]),
        _: &[String],
    ) -> (
        Result<Vec<DepotList>, DepotError>,
        Result<Vec<DepotList>, DepotError>,
    ) {
        (Ok(Vec::new()), Ok(Vec::new()))
    }
}
