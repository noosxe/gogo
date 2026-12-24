//! Runtime store (design 12 §4): cached runtime trees + manifest under
//! `<state_dir>/runtimes/` — same conventions as `state/cache.rs` (`GOGO_HOME`
//! flattens; reads never hard-fail). Installs are atomic by construction:
//! download → sha256 verify → extract to a temp dir → locate + probe the wine
//! tree → rename into place → manifest update. The archive is deleted after a
//! successful install; the manifest keeps the sha256 for re-download.
//!
//! Renderers (design 16 decision 6) use the same install path but live under
//! `<state_dir>/renderers/<id>/<ver>/<arch>/` with their own manifest.
//! [`derive`] builds the derived runtimes engine-overlay renderers run from
//! (decision 3).

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use std::io::Read as _;
use std::path::{Path, PathBuf};
use tokio_util::sync::CancellationToken;

use crate::engine::events::{ProgressEvent, working};
use crate::gog::materialize;

use super::catalog::{self, CatalogEntry, Status};
use super::error::MacAppError;

/// Store root: `<data_root>/runtimes/` (design 12 §4).
pub fn runtimes_dir() -> PathBuf {
    crate::state::data_root().join("runtimes")
}

fn tmp_dir() -> PathBuf {
    runtimes_dir().join(".tmp")
}

fn manifest_path() -> PathBuf {
    runtimes_dir().join("manifest.json")
}

/// Renderer store root: `<data_root>/renderers/` (design 16 decision 6).
pub fn renderers_dir() -> PathBuf {
    crate::state::data_root().join("renderers")
}

fn renderer_manifest_path() -> PathBuf {
    renderers_dir().join("manifest.json")
}

/// The `<arch>` level of `renderers/<id>/<ver>/<arch>/`: the arch of the
/// catalog's build of `id` (#82). x86_64 for every renderer today; an
/// ARM64EC build (`arm64ec`) joins as its own catalog entry.
pub fn renderer_arch(id: &str) -> catalog::Arch {
    catalog::find(id)
        .and_then(|e| e.arch)
        .unwrap_or(catalog::Arch::X86_64Rosetta)
}

/// Is `id` a renderer catalog entry (stored under `renderers/`)?
pub fn is_renderer(id: &str) -> bool {
    catalog::find(id).is_some_and(|e| matches!(e.kind, catalog::Kind::Renderer { .. }))
}

fn manifest_path_for(id: &str) -> PathBuf {
    if is_renderer(id) {
        renderer_manifest_path()
    } else {
        manifest_path()
    }
}

/// One cached runtime (manifest record).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ManifestEntry {
    pub id: String,
    pub version: String,
    pub sha256: String,
    /// RFC 3339.
    pub fetched_at: String,
    pub upstream_url: String,
    /// Payload path relative to the tree root: the wine binary (audit §8.1
    /// app-wrapper layout) or the tool script (winetricks).
    pub entry_rel: String,
    pub bytes: u64,
    /// The tree root when it's outside the store: a Proton build in a
    /// shared `compatibilitytools.d` (design 18 §2.2, O1). Absolute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

/// Is `id` a Proton build (design 18 §1)?
pub fn is_proton(id: &str) -> bool {
    catalog::find(id).is_some_and(|e| matches!(e.kind, catalog::Kind::Proton { .. }))
}

/// Where an entry installs: `<runtimes>/<id>/<version>/`,
/// `<renderers>/<id>/<version>/<arch>/` for a renderer, or
/// `<runtimes>/<id>/<version>/<arch>/` for a Proton build (design 18 §2.2).
fn store_root(m: &ManifestEntry) -> PathBuf {
    if let Some(arch) = catalog::find(&m.id)
        .filter(|e| matches!(e.kind, catalog::Kind::Proton { .. }))
        .and_then(|e| e.arch)
    {
        return runtimes_dir().join(&m.id).join(&m.version).join(arch.dir());
    }
    if is_renderer(&m.id) {
        renderers_dir()
            .join(&m.id)
            .join(&m.version)
            .join(renderer_arch(&m.id).dir())
    } else {
        runtimes_dir().join(&m.id).join(&m.version)
    }
}

/// Tree root of a cached entry ([`store_root`]). An x86_64 renderer stored
/// without the `<arch>` level is read where it is, as x86_64 (#82):
/// `renderers/<id>/<ver>/`, or `runtimes/<id>/<ver>/` from before the
/// renderer store (#70; cnc-ddraw). Nothing is moved or re-downloaded.
pub fn tree_root(m: &ManifestEntry) -> PathBuf {
    if let Some(p) = &m.path {
        return p.clone();
    }
    let root = store_root(m);
    if !is_renderer(&m.id)
        || renderer_arch(&m.id) != catalog::Arch::X86_64Rosetta
        || root.join(&m.entry_rel).is_file()
    {
        return root;
    }
    [renderers_dir(), runtimes_dir()]
        .into_iter()
        .map(|d| d.join(&m.id).join(&m.version))
        .find(|r| r.join(&m.entry_rel).is_file())
        .unwrap_or(root)
}

/// Is `version` a derived runtime (`<ver>+<renderer>-<rver>`, decision 3)?
pub fn is_derived(version: &str) -> bool {
    version.contains('+')
}

/// Load the runtime manifest; missing → empty; corrupt → warn + empty (06
/// §2: reads never hard-fail).
pub fn load_manifest() -> Vec<ManifestEntry> {
    load_manifest_at(&manifest_path())
}

/// Load the renderer manifest (same rules as [`load_manifest`]).
pub fn load_renderer_manifest() -> Vec<ManifestEntry> {
    load_manifest_at(&renderer_manifest_path())
}

fn load_manifest_at(path: &Path) -> Vec<ManifestEntry> {
    match std::fs::read_to_string(path) {
        Ok(raw) => serde_json::from_str(&raw).unwrap_or_else(|e| {
            tracing::warn!("runtimes manifest corrupt ({e}) — treating as empty");
            Vec::new()
        }),
        Err(_) => Vec::new(),
    }
}

pub fn save_manifest(entries: &[ManifestEntry]) -> Result<(), MacAppError> {
    save_manifest_at(&manifest_path(), entries)
}

/// Save the renderer manifest.
pub fn save_renderer_manifest(entries: &[ManifestEntry]) -> Result<(), MacAppError> {
    save_manifest_at(&renderer_manifest_path(), entries)
}

fn save_manifest_at(path: &Path, entries: &[ManifestEntry]) -> Result<(), MacAppError> {
    let path = path.to_path_buf();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let raw = serde_json::to_string_pretty(entries)
        .map_err(|e| MacAppError::Io(std::io::Error::other(e.to_string())))?;
    std::fs::write(&tmp, raw)?;
    std::fs::rename(&tmp, &path)?;
    Ok(())
}

/// The newest cached instance of `id` (optionally version-pinned), verified to
/// still exist on disk. Unpinned lookups never pick a derived runtime: those
/// are reached only by their full `<ver>+<renderer>-<rver>` version.
pub fn installed(id: &str, version: Option<&str>) -> Option<(ManifestEntry, PathBuf)> {
    let mut all = load_manifest_at(&manifest_path_for(id));
    if is_renderer(id) {
        // A renderer installed before the renderer store (#70) is in the
        // runtime manifest; [`tree_root`] finds it as x86_64.
        all.extend(load_manifest());
    }
    let mut hits: Vec<ManifestEntry> = all
        .into_iter()
        .filter(|m| {
            m.id == id
                && match version {
                    Some(v) => m.version == v,
                    None => !is_derived(&m.version),
                }
        })
        .collect();
    hits.sort_by(|a, b| b.fetched_at.cmp(&a.fetched_at));
    hits.into_iter()
        .find(|m| {
            let payload = tree_root(m).join(&m.entry_rel);
            // A shared build counts while it's still gogo's (O1): another
            // tool may have replaced it under the same name.
            payload.is_file()
                && (m.path.is_none()
                    || payload
                        .parent()
                        .is_some_and(crate::linuxapp::proton::is_managed))
        })
        .map(|m| {
            let root = tree_root(&m);
            (m, root)
        })
}

/// The proton dir of a cached Proton build: where `proton` is.
pub fn proton_dir(m: &ManifestEntry) -> PathBuf {
    let payload = tree_root(m).join(&m.entry_rel);
    payload
        .parent()
        .map_or_else(|| tree_root(m), Path::to_path_buf)
}

/// Install (download → verify → extract → probe → cache; design 12 §4). An
/// existing cache entry satisfying the request is reused without downloading.
pub async fn install(
    entry: &CatalogEntry,
    version: Option<&str>,
    http: &reqwest::Client,
    api_base: &str,
    consent: bool,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<ManifestEntry, MacAppError> {
    install_to(entry, version, http, api_base, consent, None, emit).await
}

/// Removes a temp dir on drop: a failed install leaves nothing
/// half-extracted behind.
struct TempDir(PathBuf);

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = materialize::remove_tree(&self.0);
    }
}

/// [`install`], with `shared`: for a Proton build, the `compatibilitytools.d`
/// to install into instead of the store (design 18 §2.2, O1); ignored for
/// any other entry. The build is extracted into a hidden temp dir there,
/// checked, marked ([`crate::linuxapp::proton::MARKER`]) and renamed to its
/// version (`GE-ProtonX-Y`). A name another tool already uses is left alone:
/// the build goes into the store instead, and an event says so.
pub async fn install_to(
    entry: &CatalogEntry,
    version: Option<&str>,
    http: &reqwest::Client,
    api_base: &str,
    consent: bool,
    shared: Option<&Path>,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<ManifestEntry, MacAppError> {
    let stop = CancellationToken::new();
    let done = install_stoppable(
        entry,
        version,
        http,
        api_base,
        consent,
        shared,
        &stop,
        &mut || true,
        emit,
    )
    .await?;
    Ok(done.expect("nothing stops it"))
}

/// [`install_to`] that `stop` can end while it looks up the release or downloads: the
/// partial files are removed and the answer is `None`. `committed` is called once the
/// downloads are in, to give up on stopping: `false` is a stop that got in first.
#[allow(clippy::too_many_arguments)]
pub async fn install_stoppable(
    entry: &CatalogEntry,
    version: Option<&str>,
    http: &reqwest::Client,
    api_base: &str,
    consent: bool,
    shared: Option<&Path>,
    stop: &CancellationToken,
    committed: &mut dyn FnMut() -> bool,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<Option<ManifestEntry>, MacAppError> {
    use crate::linuxapp::proton;
    match &entry.status {
        Status::Available | Status::Tool => {}
        Status::Gone { since, story } => {
            return Err(MacAppError::RuntimeDownloadFailed {
                url: entry.id.into(),
                reason: format!("upstream gone since {since} — {story}"),
            });
        }
        // D9: consent downloads only through the interactive EULA prompt
        // (mac-app runtime menu); `consent` records that it happened.
        Status::ConsentRequired if consent => {}
        Status::ConsentRequired if matches!(entry.kind, catalog::Kind::Renderer { .. }) => {
            return Err(MacAppError::RuntimeDownloadFailed {
                url: entry.id.into(),
                reason: format!(
                    "{} needs your consent first ({}): `gogo mac-app` asks on a terminal, \
                     or set {} = \"yes\" in {}",
                    entry.id,
                    entry.license,
                    super::d3dmetal::KEY,
                    super::d3dmetal::config_path().display()
                ),
            });
        }
        Status::ConsentRequired => {
            return Err(MacAppError::RuntimeDownloadFailed {
                url: entry.id.into(),
                reason: "the GPTK download needs your consent to Apple's licence: pick \
                         it in `gogo mac-app --runtime` on a terminal, or use a mounted \
                         copy with `gogo mac-app --runtime gptk --runtime-path <dir>`"
                    .into(),
            });
        }
    }

    let probe = catalog::probe(entry, version, http, api_base);
    let Some(rel) = stop.run_until_cancelled(probe).await else {
        return Ok(None);
    };
    let rel = rel?;
    if let Some((m, _)) = installed(entry.id, Some(&rel.tag)) {
        emit(&ProgressEvent::Warn {
            message: format!("{} {} already cached — reusing", entry.id, rel.tag),
        });
        return Ok(Some(m));
    }

    let proton_kind = match entry.kind {
        catalog::Kind::Proton { appid, sha512 } => Some((appid, sha512)),
        _ => None,
    };
    let mut shared = shared
        .filter(|_| proton_kind.is_some())
        .map(Path::to_path_buf);
    if let Some(tools) = shared.clone() {
        let named = tools.join(&rel.tag);
        if named.symlink_metadata().is_ok() {
            if !proton::is_managed(&named) {
                emit(&ProgressEvent::Warn {
                    message: format!(
                        "{} exists and isn't gogo's (no {}): leaving it alone and \
                         installing {} {} into gogo's store instead",
                        named.display(),
                        proton::MARKER,
                        entry.id,
                        rel.tag
                    ),
                });
                shared = None;
            } else if let Ok(marker) = proton::check_managed(&named)
                && rel
                    .sha256
                    .as_deref()
                    .is_some_and(|s| s.eq_ignore_ascii_case(&marker.archive_sha256))
            {
                // gogo's own, intact, but not in the manifest: adopt it.
                let m = ManifestEntry {
                    id: entry.id.into(),
                    version: rel.tag.clone(),
                    sha256: marker.archive_sha256,
                    fetched_at: crate::time::autosi_offset(jiff::Timestamp::now()),
                    upstream_url: rel.asset_url.clone(),
                    entry_rel: "proton".into(),
                    bytes: dir_size(&named)?,
                    path: Some(named),
                };
                record(&m)?;
                return Ok(Some(m));
            } else {
                // gogo's own, changed or broken: reinstalled in place (§2.2).
                std::fs::remove_dir_all(&named)?;
            }
        }
    }

    emit(&ProgressEvent::RuntimeDownloadStarted {
        id: entry.id.into(),
        version: rel.tag.clone(),
        bytes: rel.size,
    });

    std::fs::create_dir_all(tmp_dir())?;
    let part = tmp_dir().join(format!(
        "{}-{}.{}.part",
        entry.id,
        rel.tag,
        archive_ext(&rel.asset_name)
    ));
    // A GE-Proton is 540 MiB: past the probe client's total timeout.
    let long = match proton_kind {
        Some(_) => Some(catalog::download_client()?),
        None => None,
    };
    let download = download_verified(long.as_ref().unwrap_or(http), &rel, &part, entry.id, emit);
    let Some(actual) = stop.run_until_cancelled(download).await else {
        let _ = std::fs::remove_file(&part);
        return Ok(None);
    };
    let actual = actual?;
    if let Some((_, sha512)) = proton_kind {
        // The release's `.sha512sum`, beside GitHub's sha256 (design 18 §1).
        let got = working(emit, &format!("checking {}", rel.asset_name), || {
            sha512_file(&part)
        })?;
        if !got.eq_ignore_ascii_case(sha512) {
            let _ = std::fs::remove_file(&part);
            return Err(MacAppError::RuntimeDownloadFailed {
                url: rel.asset_url.clone(),
                reason: format!(
                    "sha512 {got} differs from the release's .sha512sum {sha512}; the \
                     archive was discarded"
                ),
            });
        }
    }
    // The engine's dylib closure (#62), pinned like the engine itself.
    let frameworks_part = match &entry.frameworks {
        Some(fw) => {
            let fw_rel = catalog::probe_pinned(&fw.asset, http, api_base).await?;
            let fw_part = tmp_dir().join(format!(
                "{}-{}-frameworks.{}.part",
                entry.id,
                rel.tag,
                archive_ext(&fw_rel.asset_name)
            ));
            let download = download_verified(http, &fw_rel, &fw_part, entry.id, emit);
            let got = stop.run_until_cancelled(download).await;
            if !matches!(got, Some(Ok(_))) {
                let _ = std::fs::remove_file(&part);
                let _ = std::fs::remove_file(&fw_part);
                return match got {
                    Some(Err(e)) => Err(e),
                    _ => Ok(None),
                };
            }
            Some(fw_part)
        }
        None => None,
    };

    // The last moment a stop is heeded: from here the tree is laid out. The caller
    // decides it, so that no stop falls between this check and what it is told.
    if stop.is_cancelled() || !committed() {
        let _ = std::fs::remove_file(&part);
        if let Some(fw) = &frameworks_part {
            let _ = std::fs::remove_file(fw);
        }
        return Ok(None);
    }

    // Extract to a temp dir (decoder by archive extension), then locate +
    // probe the payload — blocking work. With a Frameworks set the layout is
    // design 16's `{engine,Frameworks}`: the engine tree is moved to
    // `engine/`, the dylibs to `Frameworks/`.
    let extract_dir = match &shared {
        // Hidden, and a level deeper than Steam looks: never seen as a build.
        Some(tools) => tools.join(format!(".gogo-tmp-{}-{}", rel.tag, std::process::id())),
        None => tmp_dir().join(format!("{}-{}", entry.id, rel.tag)),
    };
    // What a killed run left must go, read-only folders and all.
    match materialize::remove_tree(&extract_dir) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            let why = format!("removing {}: {e}", extract_dir.display());
            return Err(std::io::Error::new(e.kind(), why).into());
        }
        _ => {}
    }
    std::fs::create_dir_all(&extract_dir)?;
    let _cleanup = TempDir(extract_dir.clone());
    let archive = part.clone();
    let asset_name = rel.asset_name.clone();
    let extract_dir2 = extract_dir.clone();
    let fw_job = frameworks_part
        .clone()
        .zip(entry.frameworks.as_ref().map(|f| f.dir));
    let subdir = match entry.kind {
        catalog::Kind::Renderer { subdir, .. } => subdir,
        _ => None,
    };
    let unpacking = format!("unpacking {}", rel.asset_name);
    emit(&ProgressEvent::WorkStarted {
        step: unpacking.clone(),
    });
    let bytes = tokio::task::spawn_blocking(move || -> Result<u64, MacAppError> {
        match fw_job {
            None if subdir.is_some() => {
                let dir = subdir.expect("checked");
                if unpack_subtree(&archive, dir, &extract_dir2)? == 0 {
                    return Err(MacAppError::RuntimeInvalid {
                        path: archive.clone(),
                        reason: format!("nothing under {dir}"),
                    });
                }
            }
            None => unpack(&archive, &asset_name, &extract_dir2)?,
            Some((fw_archive, fw_dir)) => {
                let raw = extract_dir2.join(".raw");
                unpack(&archive, &asset_name, &raw)?;
                let engine = engine_dir_in(&raw).ok_or_else(|| MacAppError::RuntimeInvalid {
                    path: raw.clone(),
                    reason: "engine archive has no <dir>/bin/wine".into(),
                })?;
                std::fs::rename(&engine, extract_dir2.join("engine"))?;
                std::fs::remove_dir_all(&raw)?;
                let n = unpack_dylibs(&fw_archive, fw_dir, &extract_dir2.join("Frameworks"))?;
                if n == 0 {
                    return Err(MacAppError::RuntimeInvalid {
                        path: fw_archive,
                        reason: format!("no *.dylib under {fw_dir}"),
                    });
                }
            }
        }
        dir_size(&extract_dir2)
    })
    .await
    .map_err(|e| MacAppError::RuntimeDownloadFailed {
        url: rel.asset_url.clone(),
        reason: format!("extract task: {e}"),
    });
    emit(&ProgressEvent::WorkDone { step: unpacking });
    let bytes = bytes??;
    if let Some(fw) = &entry.frameworks {
        std::fs::write(
            extract_dir.join("NOTICES.txt"),
            notices_text(entry, &rel, fw, &extract_dir.join("Frameworks"))?,
        )?;
        // After the notices: gogo's own file has no licence line (#1194). Set-up
        // writes it into a runtime installed before, and warns if it can't.
        if super::vulkan::engine_has_driver(entry.id)
            && let Err(e) = super::vulkan::write_driver(&extract_dir.join("Frameworks"))
        {
            tracing::warn!(runtime = entry.id, error = %e, "no Vulkan driver file");
        }
    }

    // Locate the payload and prove it BEFORE committing anything: wine trees
    // must run; tool scripts must exist and be made executable.
    let entry_rel = match entry.kind {
        catalog::Kind::Wine => {
            let (wine, _version) = locate_and_probe(&extract_dir)?;
            if entry.frameworks.is_some() {
                // `wine --version` loads none of the closure; wineserver links
                // libinotify, so this proves `Frameworks/` resolves.
                super::runtime::probe_tree(&wine.with_file_name("wineserver"))?;
            }
            wine.strip_prefix(&extract_dir)
                .expect("payload inside the extract dir")
                .to_string_lossy()
                .into_owned()
        }
        catalog::Kind::Tool { payload, .. } | catalog::Kind::Renderer { payload, .. } => {
            let f = locate_named_file(&extract_dir, payload).ok_or_else(|| {
                MacAppError::RuntimeInvalid {
                    path: extract_dir.clone(),
                    reason: format!("archive contains no '{payload}'"),
                }
            })?;
            if payload == "winetricks" {
                #[cfg(unix)]
                {
                    use std::os::unix::fs::PermissionsExt as _;
                    let mut perm = std::fs::metadata(&f)?.permissions();
                    perm.set_mode(0o755);
                    std::fs::set_permissions(&f, perm)?;
                }
            }
            f.strip_prefix(&extract_dir)
                .expect("payload inside the extract dir")
                .to_string_lossy()
                .into_owned()
        }
        catalog::Kind::Proton { appid, .. } => {
            // The build's root is where `toolmanifest.vdf` is (the
            // archive's top dir); `proton` must be beside it.
            let manifest =
                locate_named_file(&extract_dir, proton::TOOLMANIFEST).ok_or_else(|| {
                    MacAppError::RuntimeInvalid {
                        path: extract_dir.clone(),
                        reason: format!("archive contains no '{}'", proton::TOOLMANIFEST),
                    }
                })?;
            let dir = manifest
                .parent()
                .expect("a file has a parent")
                .to_path_buf();
            if !dir.join("proton").is_file() {
                return Err(MacAppError::RuntimeInvalid {
                    path: dir,
                    reason: format!("no 'proton' beside {}", proton::TOOLMANIFEST),
                });
            }
            // R2: a container the pinned umu can't fetch fails the install.
            let needs = proton::require_tool_appid(&dir)
                .map_err(|reason| MacAppError::RuntimeInvalid {
                    path: dir.clone(),
                    reason,
                })?
                .ok_or_else(|| MacAppError::RuntimeInvalid {
                    path: dir.clone(),
                    reason: format!("{} names no require_tool_appid", proton::TOOLMANIFEST),
                })?;
            if let Err(why) = proton::check_appid(&needs) {
                return Err(MacAppError::Umu(format!(
                    "{} {}: {why}. Bump umu in gogo's catalog (with this \
                     GE-Proton, in one commit) or pin an older {}",
                    entry.id, rel.tag, entry.id
                )));
            }
            if needs != appid {
                return Err(MacAppError::RuntimeInvalid {
                    path: dir,
                    reason: format!(
                        "require_tool_appid is {needs}; the catalog records {appid} for \
                         {} {}",
                        entry.id, rel.tag
                    ),
                });
            }
            let marker = proton::marker_for(&dir, &format!("{}/{}", entry.id, rel.tag), &actual)?;
            proton::write_marker(&dir, &marker)?;
            dir.join("proton")
                .strip_prefix(&extract_dir)
                .expect("payload inside the extract dir")
                .to_string_lossy()
                .into_owned()
        }
    };

    if let catalog::Kind::Renderer { notice, .. } | catalog::Kind::Tool { notice, .. } = entry.kind
    {
        // The bundles that use it copy this (design 10 §8, as for runtimes).
        std::fs::write(
            extract_dir.join("NOTICES.txt"),
            format!(
                "{} {} — {}\n  {}\n\nDownloaded by gogo on this {} from the upstream \
                 release; gogo doesn't redistribute it.\n{}",
                entry.id,
                rel.tag,
                entry.license,
                rel.asset_url,
                if cfg!(target_os = "macos") {
                    "Mac"
                } else {
                    "machine"
                },
                notice.map(|n| format!("\n{n}")).unwrap_or_default()
            ),
        )?;
    }

    // Commit: rename into place, drop the archive, update the manifest.
    let mut m = ManifestEntry {
        id: entry.id.into(),
        version: rel.tag.clone(),
        sha256: actual,
        fetched_at: crate::time::autosi_offset(jiff::Timestamp::now()),
        upstream_url: rel.asset_url.clone(),
        entry_rel,
        bytes,
        path: None,
    };
    if let Some(tools) = &shared {
        // The build itself takes the name; the temp dir around it goes.
        let named = tools.join(&rel.tag);
        let build = extract_dir.join(&m.entry_rel);
        let build = build.parent().expect("proton has a parent");
        if named.symlink_metadata().is_ok() {
            return Err(MacAppError::Proton(format!(
                "{} appeared while gogo was installing; nothing was changed there",
                named.display()
            )));
        }
        std::fs::rename(build, &named)?;
        m.entry_rel = "proton".into();
        m.path = Some(named);
    } else {
        let dest = store_root(&m);
        std::fs::create_dir_all(dest.parent().expect("dest has a parent"))?;
        let _ = std::fs::remove_dir_all(&dest);
        std::fs::rename(&extract_dir, &dest)?;
    }
    let _ = std::fs::remove_file(&part);
    if let Some(p) = &frameworks_part {
        let _ = std::fs::remove_file(p);
    }

    record(&m)?;
    if matches!(
        entry.kind,
        catalog::Kind::Tool { .. } | catalog::Kind::Renderer { .. }
    ) {
        emit(&ProgressEvent::ToolProvisioned {
            id: entry.id.into(),
            version: rel.tag.clone(),
        });
    } else {
        emit(&ProgressEvent::RuntimeDownloadFinished {
            id: entry.id.into(),
            version: rel.tag.clone(),
        });
    }
    Ok(Some(m))
}

/// Add or replace `m` in its manifest.
fn record(m: &ManifestEntry) -> Result<(), MacAppError> {
    let path = manifest_path_for(&m.id);
    let mut manifest: Vec<ManifestEntry> = load_manifest_at(&path)
        .into_iter()
        .filter(|e| !(e.id == m.id && e.version == m.version))
        .collect();
    manifest.push(m.clone());
    save_manifest_at(&path, &manifest)
}

/// `<ver>+<renderer>-<rver>`: the version of the derived runtime for a base
/// runtime version and a renderer (design 16 decision 3).
pub fn derived_version(base_version: &str, renderer: &ManifestEntry) -> String {
    format!("{base_version}+{}-{}", renderer.id, renderer.version)
}

/// The derived runtime for `base` × `renderer` (design 16 decision 3):
/// `runtimes/<id>/<ver>+<renderer>-<rver>/`, built once and shared by every
/// game using that pair. `engine/` is an APFS clone of the base engine with
/// the renderer's `<arch>-windows`/`<arch>-unix` dirs copied over
/// `lib/wine/`; `Frameworks` is a relative symlink to the base's. The base
/// runtime is never written. An existing derived runtime is reused as is
/// (immutable: a bumped input gets a new version, never a patch).
pub fn derive(
    base: &ManifestEntry,
    renderer: &ManifestEntry,
) -> Result<ManifestEntry, MacAppError> {
    let version = derived_version(&base.version, renderer);
    if let Some((m, _)) = installed(&base.id, Some(&version)) {
        return Ok(m);
    }
    let base_root = tree_root(base);
    let invalid = |path: &Path, reason: String| MacAppError::RuntimeInvalid {
        path: path.to_path_buf(),
        reason,
    };
    if catalog::find(&base.id).is_some_and(|e| e.vendor_signed) {
        return Err(invalid(
            &base_root,
            format!(
                "{} is used as its vendor shipped it: gogo never clones it into a \
                 derived runtime",
                base.id
            ),
        ));
    }
    // #82: an overlay built for another arch than the base engine's.
    if let Some(entry) = catalog::find(&renderer.id) {
        catalog::check_renderer_arch(catalog::runtime_arch(&base.id), entry)
            .map_err(|e| invalid(&base_root, e))?;
    }
    if !base.entry_rel.starts_with("engine/") {
        return Err(invalid(
            &base_root,
            "a derived runtime needs the {engine,Frameworks} store layout".into(),
        ));
    }
    // The renderer's arch dirs sit next to its payload's dir
    // (`v0.80/x86_64-unix/winemetal.so` → `v0.80/`).
    let payload = tree_root(renderer).join(&renderer.entry_rel);
    let overlay_src = payload
        .parent()
        .and_then(Path::parent)
        .ok_or_else(|| invalid(&payload, "renderer payload has no arch dir".into()))?
        .to_path_buf();
    let arch_dirs: Vec<PathBuf> = std::fs::read_dir(&overlay_src)?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.is_dir()
                && p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.ends_with("-windows") || n.ends_with("-unix"))
        })
        .collect();
    if arch_dirs.is_empty() {
        return Err(invalid(
            &overlay_src,
            "renderer has no <arch>-windows/<arch>-unix dirs".into(),
        ));
    }

    std::fs::create_dir_all(tmp_dir())?;
    let work = tmp_dir().join(format!("{}-{version}", base.id));
    let _ = std::fs::remove_dir_all(&work);
    std::fs::create_dir_all(&work)?;
    let engine = work.join("engine");
    super::bundle::clone_tree(&base_root.join("engine"), &engine)?;
    let lib_wine = engine.join("lib/wine");
    let mut bytes = 0u64;
    for dir in &arch_dirs {
        let dst = lib_wine.join(dir.file_name().expect("arch dir has a name"));
        bytes += overlay(dir, &dst)?;
    }
    // Host libraries beside the renderer's `wine/` dir go to `lib/external`,
    // where its unix libs point: D3DMetal's `d3d11.so`, `dxgi.so`, … are
    // symlinks to `../../external/libd3dshared.dylib`, which loads
    // `D3DMetal.framework` beside it by `@loader_path` (host check
    // 2026-10-23: no `DYLD_*` needed).
    let external = overlay_src.parent().map(|p| p.join("external"));
    if let Some(external) = external.filter(|e| e.is_dir()) {
        bytes += overlay(&external, &engine.join("lib/external"))?;
    }
    if base_root.join("Frameworks").is_dir() {
        #[cfg(unix)]
        std::os::unix::fs::symlink(
            Path::new("..").join(&base.version).join("Frameworks"),
            work.join("Frameworks"),
        )?;
    }
    let mut notices = std::fs::read_to_string(base_root.join("NOTICES.txt")).unwrap_or_default();
    if let Ok(r) = std::fs::read_to_string(tree_root(renderer).join("NOTICES.txt")) {
        notices.push_str(&format!(
            "\n— engine/lib/wine overlaid with {} {} —\n{r}",
            renderer.id, renderer.version
        ));
    }
    std::fs::write(work.join("NOTICES.txt"), notices)?;

    let dest = runtimes_dir().join(&base.id).join(&version);
    let _ = std::fs::remove_dir_all(&dest);
    std::fs::rename(&work, &dest)?;
    // Probed in place: the Frameworks link is relative to the final location.
    if let Err(e) = super::runtime::probe_tree(&dest.join(&base.entry_rel)) {
        let _ = std::fs::remove_dir_all(&dest);
        return Err(e);
    }
    let m = ManifestEntry {
        id: base.id.clone(),
        version,
        sha256: base.sha256.clone(),
        fetched_at: crate::time::autosi_offset(jiff::Timestamp::now()),
        upstream_url: format!(
            "derived:{}/{}+{}/{}",
            base.id, base.version, renderer.id, renderer.version
        ),
        entry_rel: base.entry_rel.clone(),
        bytes,
        path: None,
    };
    record(&m)?;
    Ok(m)
}

/// Copy `src`'s files over `dst` (recursively), replacing what is there.
/// A replaced file is unlinked first, so the copy never writes through into
/// an inode it might share with the base. Symlinks are copied as symlinks
/// (a framework's `Versions/Current -> A`). Returns the bytes copied.
fn overlay(src: &Path, dst: &Path) -> Result<u64, MacAppError> {
    std::fs::create_dir_all(dst)?;
    let mut bytes = 0;
    for e in std::fs::read_dir(src)? {
        let e = e?;
        let to = dst.join(e.file_name());
        let kind = e.file_type()?;
        if kind.is_dir() {
            bytes += overlay(&e.path(), &to)?;
            continue;
        }
        if to.symlink_metadata().is_ok() {
            std::fs::remove_file(&to)?;
        }
        if kind.is_symlink() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(std::fs::read_link(e.path())?, &to)?;
        } else {
            bytes += std::fs::copy(e.path(), &to)?;
        }
    }
    Ok(bytes)
}

/// The decoder for an asset, by name; `file` is a bare payload (a pinned
/// repository file, #106), stored as it is.
fn archive_ext(name: &str) -> &'static str {
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        "tar.gz"
    } else if name.ends_with(".zip") {
        "zip"
    } else if name.ends_with(".tar.xz") || name.ends_with(".txz") {
        "tar.xz"
    } else if name.ends_with(".tar") {
        // The umu zipapp release (design 18 §6).
        "tar"
    } else {
        "file"
    }
}

/// Download `rel` to `part` and check it against `rel.sha256` (the upstream
/// digest, or the catalog pin) and return its sha256. A mismatch deletes
/// the file.
/// How often a download's running count is sent at most (#420).
const PROGRESS_EVERY: std::time::Duration = std::time::Duration::from_millis(100);

async fn download_verified(
    http: &reqwest::Client,
    rel: &catalog::RemoteRelease,
    part: &Path,
    id: &str,
    emit: &mut dyn FnMut(&ProgressEvent),
) -> Result<String, MacAppError> {
    let what = format!("downloading {}", rel.asset_name);
    let total = (rel.size > 0).then_some(rel.size);
    let count = |b| ProgressEvent::WorkProgress {
        step: what.clone(),
        files: None,
        files_total: None,
        bytes: Some(b),
        bytes_total: total,
    };
    // The count comes per network chunk: sent at most every PROGRESS_EVERY,
    // and always a (re)start from zero and the last count.
    let (mut last_sent, mut latest) = (None::<std::time::Instant>, None::<u64>);
    let got = download_with_retry(http, &rel.asset_url, part, &mut |b| {
        let now = std::time::Instant::now();
        if b == 0 || last_sent.is_none_or(|t| now.duration_since(t) >= PROGRESS_EVERY) {
            last_sent = Some(now);
            emit(&count(b));
            latest = None;
        } else {
            latest = Some(b);
        }
    })
    .await;
    if let Some(b) = latest {
        emit(&count(b));
    }
    emit(&ProgressEvent::WorkDone { step: what });
    got?;
    let actual = working(emit, &format!("checking {}", rel.asset_name), || {
        sha256_file(part)
    })?;
    if let Some(expected) = &rel.sha256
        && !expected.eq_ignore_ascii_case(&actual)
    {
        let _ = std::fs::remove_file(part);
        return Err(MacAppError::RuntimeChecksumMismatch {
            id: id.into(),
            expected: expected.clone(),
            actual,
        });
    }
    Ok(actual)
}

/// Unpack a tar.xz / tar.gz / tar / zip into `dest` (decoder by asset name); a
/// bare file is copied in under its own name.
fn unpack(archive: &Path, asset_name: &str, dest: &Path) -> Result<(), MacAppError> {
    std::fs::create_dir_all(dest)?;
    let file = std::fs::File::open(archive)?;
    match archive_ext(asset_name) {
        "file" => {
            let name =
                Path::new(asset_name)
                    .file_name()
                    .ok_or_else(|| MacAppError::RuntimeInvalid {
                        path: archive.to_path_buf(),
                        reason: format!("asset name '{asset_name}' is not a file name"),
                    })?;
            std::fs::copy(archive, dest.join(name))?;
        }
        "zip" => {
            // Tool zips (design 13 D2: cnc-ddraw) unpack entry-by-entry;
            // `enclosed_name` keeps members inside the extract dir.
            let zip_err = |e: zip::result::ZipError| MacAppError::Recipe(format!("zip: {e}"));
            let mut zip = zip::ZipArchive::new(file).map_err(zip_err)?;
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i).map_err(zip_err)?;
                let Some(rel_path) = entry.enclosed_name() else {
                    continue;
                };
                let out = dest.join(rel_path);
                if entry.is_dir() {
                    std::fs::create_dir_all(&out)?;
                } else {
                    if let Some(parent) = out.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    let mut out_file = std::fs::File::create(&out)?;
                    std::io::copy(&mut entry, &mut out_file)?;
                }
            }
        }
        ext => {
            let decoder: Box<dyn std::io::Read> = match ext {
                "tar.gz" => Box::new(flate2::read::GzDecoder::new(file)),
                "tar" => Box::new(file),
                _ => Box::new(xz2::read::XzDecoder::new(file)),
            };
            let mut tar = tar::Archive::new(decoder);
            tar.set_preserve_permissions(true);
            tar.unpack(dest)?;
        }
    }
    Ok(())
}

/// Unpack the members under `dir` inside a tar.xz into `dest`, `dir`
/// stripped; returns how many. Files, folders and symlinks that stay inside
/// `dest` are unpacked; any other member under `dir` fails the whole unpack.
fn unpack_subtree(archive: &Path, dir: &str, dest: &Path) -> Result<usize, MacAppError> {
    std::fs::create_dir_all(dest)?;
    let decoder = xz2::read::XzDecoder::new(std::fs::File::open(archive)?);
    let mut tar = tar::Archive::new(decoder);
    tar.set_preserve_permissions(true);
    let dir = Path::new(dir);
    let mut n = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Ok(rest) = path.strip_prefix(dir) else {
            continue;
        };
        if rest.as_os_str().is_empty() {
            continue;
        }
        unpack_member(&mut entry, rest, dest).map_err(|e| {
            let reason = format!("unpacking {}: {e}", path.display());
            // A refused member is the download's fault; a full disk isn't.
            if e.kind() == std::io::ErrorKind::InvalidData {
                MacAppError::RuntimeInvalid {
                    path: archive.to_path_buf(),
                    reason,
                }
            } else {
                MacAppError::Io(std::io::Error::new(e.kind(), reason))
            }
        })?;
        n += 1;
    }
    Ok(n)
}

/// Unpack one member as `dest/rest`. It is never written through a symlink
/// and never takes the place of an earlier member (a folder may repeat).
/// `tar`'s own confined `unpack_in` can't strip a prefix.
fn unpack_member(
    entry: &mut tar::Entry<'_, impl std::io::Read>,
    rest: &Path,
    dest: &Path,
) -> std::io::Result<()> {
    use std::path::Component;
    use tar::EntryType;
    let refuse = |why| Err(std::io::Error::new(std::io::ErrorKind::InvalidData, why));
    if !rest.components().all(|c| matches!(c, Component::Normal(_))) {
        return refuse("not a plain path");
    }
    let mut out = dest.to_path_buf();
    for part in rest.parent().into_iter().flat_map(Path::components) {
        out.push(part);
        match out.symlink_metadata() {
            Ok(m) if m.is_dir() => {}
            Ok(_) => return refuse("a parent of it is not a folder"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&out)?,
            Err(e) => return Err(e),
        }
    }
    out.extend(rest.file_name());
    let kind = entry.header().entry_type();
    match kind {
        EntryType::Regular | EntryType::Continuous | EntryType::GNUSparse => {}
        EntryType::Directory => {}
        EntryType::Symlink => {
            if !entry.link_name()?.is_some_and(|t| stays_inside(rest, &t)) {
                return refuse("a symlink that may lead out of the folder");
            }
        }
        _ => return refuse("not a file, folder or symlink"),
    }
    match out.symlink_metadata() {
        Ok(m) if !(kind.is_dir() && m.is_dir()) => return refuse("already unpacked"),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    entry.unpack(&out)?;
    Ok(())
}

/// Whether a symlink at `rest` (below the destination) to `target` stays
/// inside: relative, any `..` first, and no more of them than the link has
/// folders above it. A `..` after a name could climb from wherever that
/// name's own link leads.
fn stays_inside(rest: &Path, target: &Path) -> bool {
    use std::path::Component;
    let mut above = rest.components().count() - 1;
    let mut named = false;
    target.components().all(|c| match c {
        Component::Normal(_) => {
            named = true;
            true
        }
        Component::CurDir => true,
        Component::ParentDir if !named && above > 0 => {
            above -= 1;
            true
        }
        _ => false,
    })
}

/// Unpack only the top-level `*.dylib` members (files and symlinks) of `dir`
/// inside a tar.xz into `dest`; returns how many. Symlinks stay symlinks
/// (`libfreetype.dylib -> libfreetype.6.dylib`).
fn unpack_dylibs(archive: &Path, dir: &str, dest: &Path) -> Result<usize, MacAppError> {
    std::fs::create_dir_all(dest)?;
    let decoder = xz2::read::XzDecoder::new(std::fs::File::open(archive)?);
    let mut tar = tar::Archive::new(decoder);
    tar.set_preserve_permissions(true);
    let dir = Path::new(dir);
    let mut n = 0;
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        let Ok(rest) = path.strip_prefix(dir) else {
            continue;
        };
        let mut parts = rest.components();
        let (Some(std::path::Component::Normal(name)), None) = (parts.next(), parts.next()) else {
            continue;
        };
        let is_dylib = Path::new(name).extension().is_some_and(|e| e == "dylib");
        let kind = entry.header().entry_type();
        if is_dylib && (kind.is_file() || kind.is_symlink()) {
            entry.unpack(dest.join(name))?;
            n += 1;
        }
    }
    Ok(n)
}

/// The engine tree inside an extracted archive: `<dir>` itself or its one
/// child holding `bin/wine{,64}` (`wswine.bundle/` for Sikarugir engines).
fn engine_dir_in(dir: &Path) -> Option<PathBuf> {
    if wine_in(&dir.join("bin")).is_some() {
        return Some(dir.to_path_buf());
    }
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .find(|p| wine_in(&p.join("bin")).is_some())
}

/// `NOTICES.txt` for a store entry with a Frameworks set: the engine's
/// licence and source, then one line per installed dylib (#62).
fn notices_text(
    entry: &CatalogEntry,
    rel: &catalog::RemoteRelease,
    fw: &catalog::FrameworksSet,
    frameworks: &Path,
) -> Result<String, MacAppError> {
    let mut out = format!(
        "{} {} — {}\n  {}\n\n\
         Frameworks/ — the engine's dylib closure, from {} ({}), installed by\n\
         gogo on this Mac. gogo downloads these; it doesn't redistribute them.\n\n",
        entry.id, rel.tag, entry.license, rel.asset_url, fw.asset.asset, fw.asset.repo,
    );
    let mut names: Vec<String> = std::fs::read_dir(frameworks)?
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_file()))
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut prefixes: Vec<&(&str, &str)> = fw.notices.iter().collect();
    prefixes.sort_by_key(|(p, _)| std::cmp::Reverse(p.len()));
    for name in names {
        let licence = prefixes.iter().find(|(p, _)| name.starts_with(p)).map_or(
            "licence not catalogued — see the upstream project",
            |(_, l)| l,
        );
        out.push_str(&format!("{name}: {licence}\n"));
    }
    Ok(out)
}

/// Base versions a sweep (`gogo runtimes prune --unused`) keeps of an id a
/// game uses: the newest pin and the one before it, to roll back to (N-1,
/// #69).
pub const KEEP_VERSIONS: usize = 2;

/// One use of a store entry (design 16 decision 6): what a game's
/// `state.toml` last applied, or what its L4 file asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Reference {
    pub gogid: String,
    /// The file that holds it: `games/<gogid>/state.toml` or the L4 file.
    pub file: PathBuf,
    /// `<id>`, `<id>/<ver>` or `<id>/<ver>+<renderer>-<rver>`.
    pub reference: String,
}

/// Every runtime and renderer reference: `games/*/state.toml` (runtime,
/// renderer), each snapshot's `<n>.toml` (`[content]`'s runtime and renderer)
/// and the L4 files (`runtime`, `renderer`). Unreadable files are
/// skipped; `path:` runtimes aren't in the store and aren't listed.
pub fn references() -> Vec<Reference> {
    let mut out = Vec::new();
    let mut push = |gogid: &str, file: &Path, r: &str| {
        if !r.is_empty() && !r.starts_with("path:") {
            out.push(Reference {
                gogid: gogid.to_string(),
                file: file.to_path_buf(),
                reference: r.to_string(),
            });
        }
    };
    let games = super::launch::games_dir();
    let in_games = std::fs::read_dir(&games)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path());
    // Games in a library (design 18 §6.1) reference the store just the same.
    let recorded = super::launch::recorded_games()
        .into_iter()
        .map(|(_, root)| root);
    for dir in in_games.chain(recorded) {
        let file = dir.join("state.toml");
        if let Ok(Some(s)) = super::launch::GameState::load(&file) {
            push(&s.gogid, &file, &s.runtime);
            push(&s.gogid, &file, &s.renderer);
        } else if let Some(s) = linux_state(&file) {
            // A `gogo linux-app` game (design 18 §6): no bundle, same keys.
            push(&s.gogid, &file, &s.runtime);
            push(&s.gogid, &file, &s.renderer);
        }
    }
    // What each snapshot was set up with: a rollback to it needs them
    // (design 20 §9.6).
    for (gogid, file, r) in crate::linuxapp::snapshots::store_references() {
        push(&gogid, &file, &r);
    }
    let l4 = super::compat::user_dir();
    for e in std::fs::read_dir(&l4).into_iter().flatten().flatten() {
        let file = e.path();
        let Some(gogid) = file
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_suffix(".toml"))
        else {
            continue;
        };
        for os in [super::compat::Os::Macos, super::compat::Os::Linux] {
            if let Ok(p) = super::compat::load_user_for(gogid, os) {
                for r in [&p.entry.runtime, &p.entry.renderer].into_iter().flatten() {
                    push(gogid, &file, r);
                }
            }
        }
    }
    out.sort_by(|a, b| (&a.gogid, &a.reference).cmp(&(&b.gogid, &b.reference)));
    out
}

/// The keys [`references`] reads from a `state.toml` without a bundle (a
/// Linux game's, `linuxapp::game::LinuxState`).
fn linux_state(file: &Path) -> Option<LinuxRefs> {
    toml::from_str(&std::fs::read_to_string(file).ok()?).ok()
}

#[derive(serde::Deserialize)]
struct LinuxRefs {
    gogid: String,
    #[serde(default)]
    runtime: String,
    #[serde(default)]
    renderer: String,
}

/// Does reference `r` keep `target` (`<id>` or `<id>/<ver>`) alive? A
/// derived runtime (`<ver>+dxmt-…`) is a use of its base `<ver>`; a
/// version-less reference resolves to, and so uses, the newest base.
fn uses(r: &str, target: &str) -> bool {
    let (rid, rver) = r.split_once('/').map_or((r, None), |(i, v)| (i, Some(v)));
    let (tid, tver) = target
        .split_once('/')
        .map_or((target, None), |(i, v)| (i, Some(v)));
    match (rid == tid, tver, rver) {
        (false, _, _) => false,
        (true, None, _) => true,
        (true, Some(t), Some(v)) => v == t || v.strip_prefix(t).is_some_and(|s| s.starts_with('+')),
        (true, Some(t), None) => installed(rid, None).is_some_and(|(m, _)| m.version == t),
    }
}

/// The derived runtimes (`<base>/<ver>+<renderer>-<rver>`) built with a
/// renderer among `targets` (`<renderer>` or `<renderer>/<rver>`).
fn derived_with_renderers(targets: &[String]) -> Vec<String> {
    let renderers: Vec<(&str, Option<&str>)> = targets
        .iter()
        .map(|t| {
            t.split_once('/')
                .map_or((t.as_str(), None), |(i, v)| (i, Some(v)))
        })
        .filter(|(id, _)| is_renderer(id))
        .collect();
    if renderers.is_empty() {
        return Vec::new();
    }
    load_manifest()
        .into_iter()
        .filter(|m| {
            m.version.split_once('+').is_some_and(|(_, made_with)| {
                renderers.iter().any(|(rid, rver)| match rver {
                    Some(v) => made_with == format!("{rid}-{v}"),
                    None => made_with.starts_with(&format!("{rid}-")),
                })
            })
        })
        .map(|m| format!("{}/{}", m.id, m.version))
        .collect()
}

/// The games (gogids, sorted, no repeats) whose state or override file
/// references `id` (any version, derived runtimes included).
pub fn users_of(id: &str) -> Vec<String> {
    let mut games: Vec<String> = references()
        .into_iter()
        .filter(|r| uses(&r.reference, id))
        .map(|r| r.gogid)
        .collect();
    games.dedup();
    games
}

/// What [`prune`] did.
#[derive(Debug, Default, Clone)]
pub struct PruneOutcome {
    /// Tree roots removed.
    pub removed: Vec<PathBuf>,
    /// Targets kept, with the references that keep them.
    pub kept: Vec<(String, Vec<Reference>)>,
    /// gogo's builds in a shared tools dir that a target named: never
    /// deleted (design 18 §2.2, R26), listed for the user to delete.
    pub shared: Vec<SharedBuild>,
}

/// One of gogo's builds in a shared tools dir, as [`prune`] reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedBuild {
    /// `<id>/<ver>`.
    pub target: String,
    pub path: PathBuf,
    pub bytes: u64,
}

/// Which of the two listings a catalogue entry is on: `gogo runtimes` or
/// `gogo renderers`, and the GUI's lists of the same names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shelf {
    /// Wine runtimes and Proton builds, with the tools provisioned for them.
    Runtimes,
    Renderers,
}

impl Shelf {
    pub fn command(self) -> &'static str {
        match self {
            Shelf::Runtimes => "runtimes",
            Shelf::Renderers => "renderers",
        }
    }

    pub fn noun(self) -> &'static str {
        match self {
            Shelf::Runtimes => "runtime",
            Shelf::Renderers => "renderer",
        }
    }

    pub fn holds(self, entry: &CatalogEntry) -> bool {
        matches!(entry.kind, catalog::Kind::Renderer { .. }) == (self == Shelf::Renderers)
    }

    /// The shelf an id (`<id>[/<ver>]`) belongs on; ids the catalog no
    /// longer has are runtimes (the store only kept those).
    pub fn of(target: &str) -> Shelf {
        let id = target.split_once('/').map_or(target, |(i, _)| i);
        match catalog::find(id) {
            Some(e) if Shelf::Renderers.holds(e) => Shelf::Renderers,
            _ => Shelf::Runtimes,
        }
    }
}

/// [`sweep`], limited to one shelf's entries.
pub fn sweep_shelf(shelf: Shelf) -> Sweep {
    let mut out = sweep();
    out.targets.retain(|t| Shelf::of(t) == shelf);
    out.kept.retain(|(t, _)| Shelf::of(t) == shelf);
    out
}

/// One directory [`prune`] deletes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneTree {
    /// `<id>/<ver>`, or `<id>` when every version goes at once.
    pub target: String,
    /// The versions the manifest has under it.
    pub versions: Vec<String>,
    pub path: PathBuf,
}

impl PruneTree {
    /// Bytes on disk. A walk of the tree, so only on request.
    pub fn bytes(&self) -> u64 {
        dir_size(&self.path).unwrap_or(0)
    }
}

/// What [`prune`] of some targets would do. Reads only.
#[derive(Debug, Default, Clone)]
pub struct PrunePlan {
    /// The directories it deletes, sorted by path.
    pub remove: Vec<PruneTree>,
    /// Targets it keeps, with the references that keep them.
    pub kept: Vec<(String, Vec<Reference>)>,
    /// gogo's builds in a shared tools dir that a target names: never
    /// deleted (design 18 §2.2, R26), listed for the user to delete.
    pub shared: Vec<SharedBuild>,
    /// Each manifest that changes, with what stays in it.
    manifests: Vec<(PathBuf, Vec<ManifestEntry>)>,
}

/// A target is `<id>` or `<id>/<ver>`, each one plain name: it is joined to a
/// store root and that directory is deleted, so nothing that names a root, a
/// parent or the store's own dot entries gets through.
pub fn check_target(target: &str) -> Result<(), MacAppError> {
    let plain = |s: &str| !s.is_empty() && !s.starts_with('.') && !s.contains(['/', '\\', '\0']);
    let (id, version) = target
        .split_once('/')
        .map_or((target, None), |(i, v)| (i, Some(v)));
    if plain(id) && version.is_none_or(plain) {
        return Ok(());
    }
    Err(MacAppError::Apps(format!(
        "'{target}' is not something in the store: give an id, or id/version"
    )))
}

/// Plan the removal of `targets` (runtimes, derived runtimes and renderers
/// alike): `<id>` takes every version, `<id>/<ver>` one version and the
/// derived runtimes built on it, from either side: a renderer takes the
/// derived runtimes made with it too. A target any game still references
/// ([`references`]) is kept and reported instead (design 16 decision 6).
pub fn plan_prune(targets: &[String]) -> Result<PrunePlan, MacAppError> {
    for target in targets {
        check_target(target)?;
    }
    // A game whose drive isn't mounted can't say what it uses: nothing here
    // can be called unused until it can.
    let away = super::launch::unreachable_games();
    if !away.is_empty() {
        let names: Vec<String> = away
            .iter()
            .map(|(id, root)| format!("{id} ({})", root.display()))
            .collect();
        return Err(MacAppError::Apps(format!(
            "can't tell what these games use, their dirs aren't there (a drive not mounted?): \
             {}. Mount it, or `gogo apps remove` the game",
            names.join(", ")
        )));
    }
    let refs = references();
    let mut out = PrunePlan::default();
    let mut targets = targets.to_vec();
    targets.extend(derived_with_renderers(&targets));
    targets.sort();
    targets.dedup();
    let mut go: Vec<(&str, Option<&str>)> = Vec::new();
    for t in &targets {
        let users: Vec<Reference> = refs
            .iter()
            .filter(|r| uses(&r.reference, t))
            .cloned()
            .collect();
        if users.is_empty() {
            go.push(t.split_once('/').map_or((t, None), |(i, v)| (i, Some(v))));
        } else {
            out.kept.push((t.clone(), users));
        }
    }
    // A derived runtime goes with its base, unless a game still uses it
    // (and then the base was kept above).
    let hit = |mid: &str, mver: &str, id: &str, ver: Option<&str>| {
        mid == id
            && ver.is_none_or(|v| {
                mver == v || mver.strip_prefix(v).is_some_and(|s| s.starts_with('+'))
            })
    };
    for (path, root) in [
        (manifest_path(), runtimes_dir()),
        (renderer_manifest_path(), renderers_dir()),
    ] {
        let all = load_manifest_at(&path);
        // A build in a shared tools dir stays, on disk and in the manifest
        // (design 18 §2.2): Steam, Lutris or Heroic may use it by name.
        for m in all.iter().filter(|m| m.path.is_some()) {
            if go.iter().any(|(id, ver)| hit(&m.id, &m.version, id, *ver)) {
                let dir = m.path.clone().expect("filtered");
                out.shared.push(SharedBuild {
                    target: format!("{}/{}", m.id, m.version),
                    bytes: dir_size(&dir).unwrap_or(m.bytes),
                    path: dir,
                });
            }
        }
        let keep: Vec<ManifestEntry> = all
            .iter()
            .filter(|m| {
                m.path.is_some() || !go.iter().any(|(id, ver)| hit(&m.id, &m.version, id, *ver))
            })
            .cloned()
            .collect();
        for (id, ver) in &go {
            let dirs: Vec<PathBuf> = match ver {
                None => vec![root.join(id)],
                Some(_) => std::fs::read_dir(root.join(id))
                    .into_iter()
                    .flatten()
                    .flatten()
                    .filter(|e| hit(id, &e.file_name().to_string_lossy(), id, *ver))
                    .map(|e| e.path())
                    .collect(),
            };
            for dir in dirs.into_iter().filter(|d| d.is_dir()) {
                let name = (dir != root.join(id))
                    .then(|| dir.file_name().map(|n| n.to_string_lossy().into_owned()))
                    .flatten();
                let versions = all
                    .iter()
                    .filter(|m| m.id == *id && m.path.is_none())
                    .filter(|m| name.as_ref().is_none_or(|n| *n == m.version))
                    .map(|m| m.version.clone())
                    .collect();
                out.remove.push(PruneTree {
                    target: name.map_or_else(|| (*id).to_string(), |n| format!("{id}/{n}")),
                    versions,
                    path: dir,
                });
            }
        }
        if keep.len() != all.len() {
            out.manifests.push((path, keep));
        }
    }
    // A tree inside another that goes is gone with it.
    out.remove.sort_by(|a, b| a.path.cmp(&b.path));
    out.remove
        .dedup_by(|later, first| later.path.starts_with(&first.path));
    Ok(out)
}

/// Remove `targets` from the store, as [`plan_prune`] says.
pub fn prune(targets: &[String]) -> Result<PruneOutcome, MacAppError> {
    apply_prune(plan_prune(targets)?)
}

/// Carry out a plan [`plan_prune`] has just made. Each store's manifest is saved as
/// soon as its own directories are gone, and after a failure it still drops what did
/// go: it never goes on listing a version that was removed.
pub fn apply_prune(plan: PrunePlan) -> Result<PruneOutcome, MacAppError> {
    let mut out = PruneOutcome {
        removed: Vec::new(),
        kept: plan.kept,
        shared: plan.shared,
    };
    for (manifest, root) in [
        (manifest_path(), runtimes_dir()),
        (renderer_manifest_path(), renderers_dir()),
    ] {
        let mut failed = Ok(());
        for tree in plan.remove.iter().filter(|t| t.path.starts_with(&root)) {
            if let Err(e) = std::fs::remove_dir_all(&tree.path) {
                failed = Err(e);
                break;
            }
            out.removed.push(tree.path.clone());
        }
        if let Some((_, keep)) = plan.manifests.iter().find(|(path, _)| *path == manifest) {
            if failed.is_ok() {
                save_manifest_at(&manifest, keep)?;
            } else {
                let mut left = load_manifest_at(&manifest);
                left.retain(|m| keep.contains(m) || root.join(&m.id).join(&m.version).is_dir());
                save_manifest_at(&manifest, &left)?;
            }
        }
        failed?;
    }
    out.removed.sort();
    Ok(out)
}

/// What a sweep offers [`prune`], and what it leaves alone and why.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Sweep {
    /// `<id>/<ver>` to hand to [`prune`], which still keeps referenced ones.
    pub targets: Vec<String>,
    /// `(<id>/<ver>, why)` for each base version the sweep keeps.
    pub kept: Vec<(String, String)>,
}

/// Plan a sweep over every cached base version (newest first by fetch
/// time):
/// - an id a game uses keeps its newest [`KEEP_VERSIONS`] (N and N-1, to
///   roll back to); older ones go unless a game uses them;
/// - the default runtime and gogo's tools keep their newest, so the next
///   build needn't download them again;
/// - any other id goes entirely.
///
/// Derived runtimes are listed on their own: only a reference keeps them,
/// they are rebuilt from their base in seconds.
pub fn sweep() -> Sweep {
    let mut all: Vec<ManifestEntry> = load_manifest();
    all.extend(load_renderer_manifest());
    all.sort_by(|a, b| (&a.id, &b.fetched_at).cmp(&(&b.id, &a.fetched_at)));
    let refs = references();
    let mut out = Sweep::default();
    let mut seen: (String, usize) = (String::new(), 0);
    for m in &all {
        let target = format!("{}/{}", m.id, m.version);
        if is_derived(&m.version) {
            out.targets.push(target);
            continue;
        }
        if seen.0 != m.id {
            seen = (m.id.clone(), 0);
        }
        seen.1 += 1;
        let tool =
            catalog::find(&m.id).is_some_and(|e| matches!(e.kind, catalog::Kind::Tool { .. }));
        let why = if refs.iter().any(|r| uses(&r.reference, &m.id)) {
            match seen.1 {
                1 => Some(format!("newest {} (a game uses {})", m.id, m.id)),
                2 => Some("the version before it, to roll back to".to_string()),
                _ => None,
            }
        } else if seen.1 == 1 && (m.id == catalog::DEFAULT_RUNTIME || m.id == catalog::GE_PROTON) {
            // GE-Proton is the Linux default (design 18 §1).
            Some("newest of the default runtime".to_string())
        } else if seen.1 == 1 && tool {
            Some("newest of a tool gogo uses".to_string())
        } else {
            None
        };
        match why {
            Some(why) => out.kept.push((target, why)),
            None => out.targets.push(target),
        }
    }
    out.targets.sort();
    out.targets.dedup();
    out.kept.sort();
    out
}

/// Find the wine tree inside an extracted archive: bare `<dir>/bin/wine{,64}`
/// or the audited app-wrapper layout `<dir>/*.app/Contents/Resources/wine/bin/
/// wine{,64}` (docs/15 §8.1); then prove it executes.
fn locate_and_probe(dir: &Path) -> Result<(PathBuf, String), MacAppError> {
    if let Some(wine) = wine_in(&dir.join("bin")) {
        let version = super::runtime::probe_tree(&wine)?;
        return Ok((wine, version));
    }
    for child in std::fs::read_dir(dir)? {
        let child = child?.path();
        if child.extension().and_then(|e| e.to_str()) == Some("app") {
            let root = child.join("Contents/Resources/wine");
            if let Some(wine) = wine_in(&root.join("bin")) {
                let version = super::runtime::probe_tree(&wine)?;
                return Ok((wine, version));
            }
        }
    }
    // Store layout with a Frameworks set: `engine/bin/wine`.
    if let Some(wine) = wine_in(&dir.join("engine/bin")) {
        let version = super::runtime::probe_tree(&wine)?;
        return Ok((wine, version));
    }
    Err(MacAppError::RuntimeInvalid {
        path: dir.to_path_buf(),
        reason: "archive has no bin/wine{,64} (bare, *.app/Contents/Resources/wine or engine/)"
            .into(),
    })
}

/// Find a named file in an extracted tool archive (bounded depth 3, shallowest
/// match wins — release tarballs put `winetricks` at root or one level down).
fn locate_named_file(dir: &Path, name: &str) -> Option<PathBuf> {
    let mut best: Option<(usize, PathBuf)> = None;
    let mut stack = vec![(0usize, dir.to_path_buf())];
    while let Some((depth, d)) = stack.pop() {
        if depth > 3 {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push((depth + 1, p));
            } else if p.file_name().and_then(|n| n.to_str()) == Some(name)
                && best.as_ref().is_none_or(|(bd, _)| depth < *bd)
            {
                best = Some((depth, p));
            }
        }
    }
    best.map(|(_, p)| p)
}

fn wine_in(bin: &Path) -> Option<PathBuf> {
    ["wine", "wine64"]
        .iter()
        .map(|n| bin.join(n))
        .find(|p| p.is_file())
}

async fn download_with_retry(
    http: &reqwest::Client,
    url: &str,
    dst: &Path,
    on_bytes: &mut dyn FnMut(u64),
) -> Result<(), MacAppError> {
    let mut last = String::new();
    for attempt in 0..3u32 {
        if attempt > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(500 * u64::from(attempt))).await;
        }
        match http.get(url).send().await {
            Ok(resp) if resp.status().is_server_error() => {
                last = format!("{} on {}", resp.status(), crate::redact::scrub_text(url));
            }
            Ok(resp) if !resp.status().is_success() => {
                return Err(MacAppError::RuntimeDownloadFailed {
                    url: url.into(),
                    reason: format!("HTTP {}", resp.status()),
                });
            }
            Ok(mut resp) => {
                let mut file = tokio::fs::File::create(dst).await.map_err(|e| {
                    MacAppError::RuntimeDownloadFailed {
                        url: url.into(),
                        reason: format!("create {}: {e}", dst.display()),
                    }
                })?;
                use tokio::io::AsyncWriteExt as _;
                let mut written = 0u64;
                on_bytes(written);
                while let Some(chunk) =
                    resp.chunk()
                        .await
                        .map_err(|e| MacAppError::RuntimeDownloadFailed {
                            url: url.into(),
                            reason: format!("download: {}", crate::redact::describe_error(&e)),
                        })?
                {
                    file.write_all(&chunk).await.map_err(|e| {
                        MacAppError::RuntimeDownloadFailed {
                            url: url.into(),
                            reason: format!("write: {e}"),
                        }
                    })?;
                    written += chunk.len() as u64;
                    on_bytes(written);
                }
                file.flush()
                    .await
                    .map_err(|e| MacAppError::RuntimeDownloadFailed {
                        url: url.into(),
                        reason: format!("flush: {e}"),
                    })?;
                return Ok(());
            }
            Err(e) => last = crate::redact::describe_error(&e),
        }
    }
    Err(MacAppError::RuntimeDownloadFailed {
        url: url.into(),
        reason: format!("unreachable after 3 attempts: {last}"),
    })
}

fn sha512_file(path: &Path) -> Result<String, MacAppError> {
    use sha2::Sha512;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha512::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
}

fn sha256_file(path: &Path) -> Result<String, MacAppError> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect())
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

/// OS-independent (design 18 §6): these run on every CI job.
#[cfg(test)]
mod archive_tests {
    use super::*;

    #[test]
    fn archive_ext_tells_plain_tar_from_compressed() {
        assert_eq!(archive_ext("umu-launcher-1.4.4-zipapp.tar"), "tar");
        assert_eq!(archive_ext("GE-Proton10-25.tar.gz"), "tar.gz");
        assert_eq!(archive_ext("wine.tar.xz"), "tar.xz");
        assert_eq!(archive_ext("cnc-ddraw.zip"), "zip");
        assert_eq!(archive_ext("winetricks"), "file");
    }

    /// Design 18 §6: the umu zipapp ships as a plain `.tar`.
    #[test]
    fn unpacks_a_plain_tar_keeping_modes() {
        let mut tar_buf = Vec::new();
        {
            let mut t = tar::Builder::new(&mut tar_buf);
            for (path, body, mode) in [
                ("umu/umu-run", &b"#!/usr/bin/env python3\n"[..], 0o755),
                ("umu/README.md", &b"umu\n"[..], 0o644),
            ] {
                let mut h = tar::Header::new_gnu();
                h.set_size(body.len() as u64);
                h.set_mode(mode);
                h.set_cksum();
                t.append_data(&mut h, path, body).unwrap();
            }
            t.finish().unwrap();
        }
        let dir = tempfile::tempdir().unwrap();
        let archive = dir.path().join("umu.tar.part");
        std::fs::write(&archive, &tar_buf).unwrap();
        let dest = dir.path().join("out");
        unpack(&archive, "umu-launcher-1.4.4-zipapp.tar", &dest).unwrap();
        let run = dest.join("umu/umu-run");
        assert_eq!(
            std::fs::read(&run).unwrap(),
            b"#!/usr/bin/env python3\n".to_vec()
        );
        assert_eq!(std::fs::read(dest.join("umu/README.md")).unwrap(), b"umu\n");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&run).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
    }

    #[cfg(unix)]
    mod subtree {
        use super::*;
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        use tar::EntryType;

        /// The folder of the test archives that gets unpacked.
        const DIR: &str = "kit.app/sub";

        /// An archive member; paths are below [`DIR`].
        enum M<'a> {
            Dir(&'a str),
            ReadOnlyDir(&'a str),
            File(&'a str, u32),
            Link(EntryType, &'a str, &'a str),
            Special(EntryType, &'a str),
        }
        use M::{Dir, File, ReadOnlyDir, Special};

        fn sym<'a>(path: &'a str, target: &'a str) -> M<'a> {
            M::Link(EntryType::Symlink, path, target)
        }

        fn hard<'a>(path: &'a str, target: &'a str) -> M<'a> {
            M::Link(EntryType::Link, path, target)
        }

        /// A `.tar.xz` of `members`; `$OUT` in a link target is `outside`.
        fn archive(members: &[M<'_>], outside: &Path) -> Vec<u8> {
            use std::io::Write as _;
            let mut t = tar::Builder::new(Vec::new());
            for m in members {
                let (kind, path, mode, body) = match m {
                    Dir(p) => (EntryType::Directory, p, 0o755, ""),
                    ReadOnlyDir(p) => (EntryType::Directory, p, 0o555, ""),
                    File(p, mode) => (EntryType::Regular, p, *mode, "body"),
                    M::Link(kind, p, _) | Special(kind, p) => (*kind, p, 0o755, ""),
                };
                let mut h = tar::Header::new_gnu();
                h.set_entry_type(kind);
                h.set_size(body.len() as u64);
                h.set_mode(mode);
                let name = format!("{DIR}/{path}");
                if let M::Link(_, _, target) = m {
                    let target = target.replace("$OUT", outside.to_str().unwrap());
                    t.append_link(&mut h, name, target).unwrap();
                } else {
                    // Written as it is: the builder refuses a `..`.
                    h.as_old_mut().name[..name.len()].copy_from_slice(name.as_bytes());
                    h.set_cksum();
                    t.append(&h, body.as_bytes()).unwrap();
                }
            }
            let mut xz = xz2::write::XzEncoder::new(Vec::new(), 1);
            xz.write_all(&t.into_inner().unwrap()).unwrap();
            xz.finish().unwrap()
        }

        /// Unpacks `members` into `<tmp>/out`, beside `<tmp>/outside/victim`,
        /// which no archive may touch.
        fn unpacked(members: &[M<'_>]) -> (tempfile::TempDir, Result<usize, MacAppError>) {
            let tmp = tempfile::tempdir().unwrap();
            let outside = tmp.path().join("outside");
            std::fs::create_dir(&outside).unwrap();
            let victim = outside.join("victim");
            std::fs::write(&victim, "keep").unwrap();
            std::fs::set_permissions(&victim, std::fs::Permissions::from_mode(0o600)).unwrap();
            let path = tmp.path().join("a.tar.xz");
            std::fs::write(&path, archive(members, &outside)).unwrap();
            let got = unpack_subtree(&path, DIR, &tmp.path().join("out"));
            (tmp, got)
        }

        fn untouched(tmp: &Path) -> bool {
            let victim = tmp.join("outside/victim");
            let meta = std::fs::metadata(&victim).unwrap();
            std::fs::read_dir(tmp.join("outside")).unwrap().count() == 1
                && std::fs::read(&victim).unwrap() == b"keep"
                && meta.mode() & 0o777 == 0o600
                && meta.nlink() == 1
        }

        /// Archives that must fail the unpack: what they try, and why they're
        /// refused.
        #[rustfmt::skip]
        fn hostile() -> Vec<(&'static str, &'static str, Vec<M<'static>>)> {
            let file = |p| File(p, 0o644);
            let (out, parent) = ("may lead out", "parent of it is not a folder");
            let (kind, taken) = ("not a file, folder or symlink", "already unpacked");
            vec![
                ("parent link, absolute", out, vec![sym("s/l", "$OUT"), file("s/l/f")]),
                ("parent link, relative", out, vec![sym("s/l", "../../outside"), file("s/l/f")]),
                ("parent link, staying inside", parent, vec![Dir("d"), sym("l", "d"), file("l/f")]),
                ("write over a file", out, vec![sym("l", "$OUT"), File("l/victim", 0o777)]),
                ("hard link to outside", kind, vec![hard("h", "$OUT/victim")]),
                ("hard link inside", kind, vec![file("a"), hard("h", "kit.app/sub/a")]),
                ("link replaced by a file", taken, vec![sym("l", "a"), file("l")]),
                ("folder replaced by a link", taken, vec![Dir("d"), sym("d", "a")]),
                ("file repeated", taken, vec![file("a"), File("a", 0o755)]),
                ("fifo", kind, vec![Special(EntryType::Fifo, "p")]),
                ("device", kind, vec![Special(EntryType::Char, "p")]),
                ("dot-dot member", "not a plain path", vec![file("../escape")]),
                ("absolute link", out, vec![sym("l", "$OUT/victim")]),
                ("link leaving", out, vec![sym("a/l", "../../x")]),
                ("`..` after a name", out, vec![sym("a", "."), sym("b", "a/..")]),
            ]
        }

        #[test]
        fn a_hostile_member_fails_the_unpack() {
            for (name, why, members) in hostile() {
                let (tmp, got) = unpacked(&members);
                assert!(untouched(tmp.path()), "{name}: outside was touched");
                let err = got.expect_err(name);
                assert!(matches!(err, MacAppError::RuntimeInvalid { .. }), "{name}");
                let err = err.to_string();
                assert!(
                    err.contains("unpacking ") && err.contains(why),
                    "{name}: {err}"
                );
                assert!(!tmp.path().join("escape").exists(), "{name}");
            }
        }

        /// A write the disk refuses is not reported as a bad download.
        #[test]
        fn a_failed_write_is_an_io_error() {
            let members = [File("d/f", 0o644), ReadOnlyDir("d"), File("d/g", 0o644)];
            let (tmp, got) = unpacked(&members);
            materialize::remove_tree(&tmp.path().join("out")).unwrap();
            let err = got.unwrap_err();
            assert!(matches!(err, MacAppError::Io(_)), "{err}");
            assert!(
                err.to_string().contains("unpacking kit.app/sub/d/g"),
                "{err}"
            );
        }

        #[test]
        fn relative_links_and_modes_survive() {
            let (tmp, got) = unpacked(&[
                File("lib/external/libshared.dylib", 0o755),
                File("lib/notes", 0o644),
                sym("lib/wine/unix/d3d11.so", "../../external/libshared.dylib"),
                File("F.framework/Versions/A/F", 0o755),
                sym("F.framework/Versions/Current", "A"),
                sym("F.framework/F", "Versions/Current/F"),
                Dir("lib"),
            ]);
            assert_eq!(got.unwrap(), 7);
            let out = tmp.path().join("out");
            for link in ["lib/wine/unix/d3d11.so", "F.framework/F"] {
                assert!(out.join(link).is_symlink(), "{link}");
                assert_eq!(std::fs::read(out.join(link)).unwrap(), b"body", "{link}");
            }
            let mode = |p| std::fs::metadata(out.join(p)).unwrap().mode() & 0o777;
            assert_eq!(mode("F.framework/Versions/A/F"), 0o755);
            assert_eq!(mode("lib/notes"), 0o644);
        }

        /// Installs `members` as the D3DMetal renderer, from a mock release.
        async fn install_kit(members: &[M<'_>]) -> Result<ManifestEntry, MacAppError> {
            let body = archive(members, Path::new("/"));
            let sha256 = format!("{:x}", Sha256::digest(&body));
            let server = wiremock::MockServer::start().await;
            let release = serde_json::json!({
                "tag_name": "v1", "prerelease": false,
                "published_at": "2026-01-01T00:00:00Z",
                "assets": [{
                    "name": "kit.tar.xz",
                    "size": body.len(),
                    "browser_download_url": format!("{}/dl", server.uri()),
                    "digest": format!("sha256:{sha256}"),
                }],
            });
            for (at, reply) in [
                (
                    "/repos/o/r/releases/tags/v1",
                    wiremock::ResponseTemplate::new(200).set_body_json(release),
                ),
                (
                    "/dl",
                    wiremock::ResponseTemplate::new(200).set_body_bytes(body),
                ),
            ] {
                wiremock::Mock::given(wiremock::matchers::path(at))
                    .respond_with(reply)
                    .mount(&server)
                    .await;
            }
            let real = catalog::find("d3dmetal").unwrap();
            let entry = CatalogEntry {
                discovery: Some(catalog::Discovery::Pinned(catalog::PinnedAsset {
                    repo: "o/r",
                    tag: "v1",
                    asset: "kit.tar.xz",
                    version: "1",
                    sha256: sha256.leak(),
                })),
                kind: catalog::Kind::Renderer {
                    payload: "d3d12.so",
                    overlay: true,
                    subdir: Some(DIR),
                    notice: None,
                },
                id: "d3dmetal",
                os: real.os,
                status: Status::ConsentRequired,
                license: real.license,
                redistributable: false,
                min_macos: None,
                arch: real.arch,
                vendor_signed: false,
                note: "test",
                frameworks: None,
            };
            let http = catalog::http_client().unwrap();
            install(&entry, None, &http, &server.uri(), true, &mut |_| {}).await
        }

        // The env guard spans install's awaits on a single thread.
        #[allow(clippy::await_holding_lock)]
        #[tokio::test]
        async fn a_refused_archive_installs_nothing_and_a_retry_works() {
            let _g = crate::test_util::env_lock();
            let home = tempfile::tempdir().unwrap();
            // SAFETY: env mutation under the env mutex.
            unsafe { std::env::set_var("GOGO_HOME", home.path()) };
            // The read-only folder must not keep the failed install behind.
            let got = install_kit(&[File("d/f", 0o644), ReadOnlyDir("d"), sym("out", "/")]).await;
            let installed = installed("d3dmetal", None);
            let store = renderers_dir().join("d3dmetal");
            let temp = tmp_dir().join("d3dmetal-v1");
            let left = store.exists() || temp.exists();
            // Nor may one that a killed run left stop the next install.
            std::fs::create_dir_all(temp.join("d")).unwrap();
            std::fs::write(temp.join("d/f"), "old").unwrap();
            let read_only = std::fs::Permissions::from_mode(0o555);
            std::fs::set_permissions(temp.join("d"), read_only).unwrap();
            let retry = install_kit(&[File("d3d12.so", 0o755)]).await;
            // Resolved while GOGO_HOME is still the test's.
            let kit = retry.map(|m| tree_root(&m));
            unsafe { std::env::remove_var("GOGO_HOME") };
            let err = got.unwrap_err().to_string();
            assert!(err.contains("unpacking kit.app/sub/out"), "{err}");
            assert!(installed.is_none() && !left);
            let kit = kit.unwrap();
            assert!(kit.join("d3d12.so").is_file() && !kit.join("d").exists());
        }
    }
}

#[cfg(test)]
mod prune_target_tests {
    use super::*;

    #[test]
    fn a_target_that_is_not_a_plain_name_deletes_nothing() {
        let _g = crate::test_util::env_lock();
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        // One level down, so even a hole reaches no further than `dir`.
        let home = dir.path().join("home");
        // SAFETY: env mutation under the env mutex.
        unsafe { std::env::set_var("GOGO_HOME", &home) };
        let cached = runtimes_dir().join("ge-proton/GE-Proton9-27");
        std::fs::create_dir_all(&cached).unwrap();
        std::fs::create_dir_all(tmp_dir()).unwrap();
        let refused: Vec<bool> = [
            "",
            ".",
            "..",
            "/",
            "/ge-proton",
            "ge-proton/",
            "ge-proton/..",
            "ge-proton/.",
            "ge-proton/a/b",
            "../runtimes",
            ".tmp",
        ]
        .iter()
        .map(|t| prune(&[t.to_string()]).is_err())
        .collect();
        let (kept, tmp) = (cached.is_dir(), tmp_dir().is_dir());
        let planned = plan_prune(&["ge-proton/GE-Proton9-27".into(), "ge-proton".into()]);
        unsafe { std::env::remove_var("GOGO_HOME") };
        assert!(refused.iter().all(|r| *r), "{refused:?}");
        assert!(kept && tmp);
        let planned = planned.unwrap();
        let targets: Vec<&str> = planned.remove.iter().map(|t| t.target.as_str()).collect();
        assert_eq!(targets, ["ge-proton"]);
        assert!(cached.is_dir(), "a plan deletes nothing");
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_prune_leaves_no_manifest_naming_what_is_gone() {
        use std::os::unix::fs::PermissionsExt as _;
        let _g = crate::test_util::env_lock();
        let scratch = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target");
        std::fs::create_dir_all(&scratch).unwrap();
        let dir = tempfile::tempdir_in(scratch).unwrap();
        // SAFETY: env mutation under the env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        let entry = |id: &str, version: &str| ManifestEntry {
            id: id.into(),
            version: version.into(),
            sha256: String::new(),
            fetched_at: String::new(),
            upstream_url: String::new(),
            entry_rel: String::new(),
            bytes: 0,
            path: None,
        };
        let runtime = runtimes_dir().join("ge-proton/V1");
        let renderer = renderers_dir().join("cnc-ddraw/v1");
        std::fs::create_dir_all(&runtime).unwrap();
        std::fs::create_dir_all(renderer.join("x86")).unwrap();
        save_manifest(&[entry("ge-proton", "V1")]).unwrap();
        save_renderer_manifest(&[entry("cnc-ddraw", "v1")]).unwrap();
        // The renderer's tree can't be removed.
        let held = renderers_dir().join("cnc-ddraw");
        let mode = |m| std::fs::set_permissions(&held, std::fs::Permissions::from_mode(m));
        mode(0o500).unwrap();
        let planned = plan_prune(&["ge-proton".into(), "cnc-ddraw".into()]).unwrap();
        let done = apply_prune(planned);
        mode(0o700).unwrap();
        let (runtimes, renderers) = (load_manifest(), load_renderer_manifest());
        let (gone, kept) = (!runtime.exists(), renderer.exists());
        unsafe { std::env::remove_var("GOGO_HOME") };
        // Root can remove it anyway; then there is no failure to look at.
        if done.is_err() {
            assert!(gone && runtimes.is_empty(), "{runtimes:?}");
            assert!(kept && renderers.len() == 1, "{renderers:?}");
        }
    }
}

#[cfg(test)]
mod linux_reference_tests {
    use super::*;

    #[test]
    fn linux_games_and_their_l4_keep_their_proton() {
        let _g = crate::test_util::env_lock();
        let home = tempfile::tempdir().unwrap();
        // SAFETY: env mutation under the env mutex.
        unsafe { std::env::set_var("GOGO_HOME", home.path()) };
        let game = super::super::launch::games_dir().join("1207659013");
        std::fs::create_dir_all(&game).unwrap();
        std::fs::write(
            game.join("state.toml"),
            "schema = 1\ngogid = \"1207659013\"\nruntime = \"ge-proton/GE-Proton10-34\"\n\
             renderer = \"wined3d\"\numu_id = \"umu-0\"\nprotonfix = \"none\"\n\
             stamp = \"x\"\ngogo_version = \"0\"\n",
        )
        .unwrap();
        let l4 = super::super::compat::user_path("1435582019");
        std::fs::create_dir_all(l4.parent().unwrap()).unwrap();
        std::fs::write(
            &l4,
            "[platforms.linux]\nruntime = \"ge-proton/GE-Proton9-27\"\n",
        )
        .unwrap();
        let refs: Vec<(String, String)> = references()
            .into_iter()
            .map(|r| (r.gogid, r.reference))
            .collect();
        unsafe { std::env::remove_var("GOGO_HOME") };
        assert!(
            refs.contains(&("1207659013".into(), "ge-proton/GE-Proton10-34".into())),
            "{refs:?}"
        );
        assert!(
            refs.contains(&("1435582019".into(), "ge-proton/GE-Proton9-27".into())),
            "{refs:?}"
        );
    }
}

#[cfg(all(test, target_os = "macos"))]
pub(crate) mod store_tests {
    use super::*;

    /// Point GOGO_HOME at `dir` for the test's lifetime (env mutex held).
    fn env_home(dir: &Path) -> std::sync::MutexGuard<'static, ()> {
        let guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir) };
        guard
    }

    fn sha256_hex(b: &[u8]) -> String {
        let mut h = Sha256::new();
        h.update(b);
        h.finalize().iter().map(|x| format!("{x:02x}")).collect()
    }

    /// A tar.xz with the audited wrapper layout: `Wine Staging.app/Contents/
    /// Resources/wine/bin/wine` (executable fake) + a decoy Info.plist.
    fn fake_wrapper_tar() -> Vec<u8> {
        use std::io::Write as _;
        let mut tar_buf = Vec::new();
        {
            let mut t = tar::Builder::new(&mut tar_buf);
            let script = b"#!/bin/sh\necho wine-11.18-fake\n";
            let mut h = tar::Header::new_gnu();
            h.set_size(script.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            t.append_data(
                &mut h,
                "Wine Staging.app/Contents/Resources/wine/bin/wine",
                &script[..],
            )
            .unwrap();
            let mut h2 = tar::Header::new_gnu();
            h2.set_size(5);
            h2.set_mode(0o644);
            h2.set_cksum();
            t.append_data(
                &mut h2,
                "Wine Staging.app/Contents/Info.plist",
                &b"plist"[..],
            )
            .unwrap();
            t.finish().unwrap();
        }
        let mut xz = xz2::write::XzEncoder::new(Vec::new(), 6);
        xz.write_all(&tar_buf).unwrap();
        xz.finish().unwrap()
    }

    /// wiremock standing in for GitHub: `/releases/latest` + the asset URL.
    /// The asset mock expects exactly one hit, so cache-reuse is provable.
    async fn mock_github(body: &[u8], digest: &str) -> wiremock::MockServer {
        let server = wiremock::MockServer::start().await;
        let asset_url = format!("{}/download/wine-staging-11.18-osx64.tar.xz", server.uri());
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases/latest",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tag_name": "11.18",
                    "prerelease": false,
                    "published_at": "2026-09-25T15:27:03Z",
                    "assets": [{
                        "name": "wine-staging-11.18-osx64.tar.xz",
                        "size": body.len(),
                        "browser_download_url": asset_url,
                        "digest": digest,
                    }],
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/download/wine-staging-11.18-osx64.tar.xz",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
            .mount(&server)
            .await;
        server
    }

    // The env guard must span install's awaits: GOGO_HOME is read throughout.
    // Safe: the test runtime is single-threaded and no other task touches env.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn install_round_trip_wrapper_layout() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let body = fake_wrapper_tar();
        let server = mock_github(&body, &format!("sha256:{}", sha256_hex(&body))).await;
        let entry = catalog::find("wine-staging").unwrap();
        let http = catalog::http_client().unwrap();

        let m = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(m.version, "11.18");
        assert_eq!(
            m.entry_rel,
            "Wine Staging.app/Contents/Resources/wine/bin/wine"
        );
        let root = tree_root(&m);
        assert!(root.join(&m.entry_rel).is_file());
        assert_eq!(m.sha256, sha256_hex(&body));

        // Reuse: a second install must not hit the download URL again.
        let m2 = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(m2.version, "11.18");
        server.verify().await;

        assert!(installed("wine-staging", Some("11.18")).is_some());
        assert!(installed("wine-staging", Some("9.0")).is_none());

        // Prune removes the tree + the manifest entries.
        let removed = prune(&["wine-staging".to_string()]).unwrap().removed;
        assert_eq!(removed, vec![runtimes_dir().join("wine-staging")]);
        assert!(installed("wine-staging", None).is_none());
    }

    // Same env-guard-spanning-await justification as above.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn checksum_mismatch_detected() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let body = fake_wrapper_tar();
        let server = mock_github(&body, "sha256:deadbeef").await;
        let entry = catalog::find("wine-staging").unwrap();
        let http = catalog::http_client().unwrap();
        let err = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, MacAppError::RuntimeChecksumMismatch { .. }));
        assert!(load_manifest().is_empty());
    }

    #[tokio::test]
    // Same env-guard-spanning-await justification as above.
    #[allow(clippy::await_holding_lock)]
    async fn gptk_and_tools_are_gated() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let server = wiremock::MockServer::start().await;
        let http = catalog::http_client().unwrap();
        let err = install(
            catalog::find("gptk").unwrap(),
            None,
            &http,
            &server.uri(),
            false,
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("consent"));
        // Tools are no longer hard-gated: the server has no such file.
        let err = install(
            catalog::find("winetricks").unwrap(),
            None,
            &http,
            &server.uri(),
            false,
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(matches!(err, MacAppError::PinGone { .. }));
        let err = install(
            catalog::find("wine-crossover").unwrap(),
            None,
            &http,
            &server.uri(),
            false,
            &mut |_| {},
        )
        .await
        .unwrap_err();
        assert!(err.to_string().contains("gone since 2026-10-19"));
    }

    #[tokio::test]
    // Same env-guard-spanning-await justification as above.
    #[allow(clippy::await_holding_lock)]
    async fn gptk_consent_flag_enables_download() {
        // D9: the interactive EULA Confirm records consent; install then
        // proceeds like any Available entry.
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let body = fake_wrapper_tar();
        let server = mock_github(&body, &format!("sha256:{}", sha256_hex(&body))).await;
        // gptk lives in its own repo: serve that release path too.
        let gptk_url = format!("{}/download/game-porting-toolkit-3.0.tar.xz", server.uri());
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/game-porting-toolkit/releases/latest",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tag_name": "3.0",
                    "prerelease": false,
                    "published_at": "2026-09-25T15:27:03Z",
                    "assets": [{
                        "name": "game-porting-toolkit-3.0.tar.xz",
                        "size": body.len(),
                        "browser_download_url": gptk_url,
                        "digest": format!("sha256:{}", sha256_hex(&body)),
                    }],
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/download/game-porting-toolkit-3.0.tar.xz",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(body.to_vec()))
            .mount(&server)
            .await;
        let entry = catalog::find("gptk").unwrap();
        let http = catalog::http_client().unwrap();
        let m = install(entry, None, &http, &server.uri(), true, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(m.id, "gptk");
        assert!(installed("gptk", None).is_some());
    }

    /// A winetricks entry pinned (#106) to `body` as `version`, and
    /// wiremock answering for it the GitHub way: the contents API, then the
    /// raw file, which expects exactly `hits` downloads.
    pub(crate) async fn mock_winetricks(
        body: &[u8],
        version: &'static str,
        hits: u64,
    ) -> (wiremock::MockServer, &'static CatalogEntry) {
        mock_winetricks_serving(body, body, version, hits).await
    }

    /// [`mock_winetricks`], but the raw file serves `served`.
    async fn mock_winetricks_serving(
        body: &[u8],
        served: &[u8],
        version: &'static str,
        hits: u64,
    ) -> (wiremock::MockServer, &'static CatalogEntry) {
        let server = wiremock::MockServer::start().await;
        let raw = format!("/raw/{version}/src/winetricks");
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Winetricks/winetricks/contents/src/winetricks",
            ))
            .and(wiremock::matchers::query_param("ref", version))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "type": "file", "name": "winetricks", "sha": "test-blob",
                    "size": body.len(),
                    "download_url": format!("{}{raw}", server.uri()),
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(raw))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(served.to_vec()))
            .expect(hits)
            .mount(&server)
            .await;
        let real = catalog::find("winetricks").unwrap();
        let entry: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
            id: real.id,
            os: &[catalog::Os::Macos],
            kind: catalog::Kind::Tool {
                payload: "winetricks",
                notice: None,
                runtimes: &[],
            },
            status: Status::Tool,
            discovery: Some(catalog::Discovery::PinnedFile(catalog::PinnedFile {
                repo: "Winetricks/winetricks",
                tag: version,
                path: "src/winetricks",
                version,
                git_sha: "test-blob",
                sha256: leak(sha256_hex(body)),
            })),
            license: real.license,
            redistributable: true,
            min_macos: None,
            arch: real.arch,
            vendor_signed: false,
            note: "test",
            frameworks: None,
        }));
        (server, entry)
    }

    #[tokio::test]
    // The env guard must span install's awaits: GOGO_HOME is read throughout.
    // Safe: the test runtime is single-threaded and no other task touches env.
    #[allow(clippy::await_holding_lock)]
    async fn winetricks_provisioning_round_trip() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        // The bare script, as raw.githubusercontent.com serves it.
        let body = b"#!/bin/sh\nWINETRICKS_VERSION=20260125\n";
        let (server, entry) = mock_winetricks(body, "20260125", 1).await;
        let http = catalog::http_client().unwrap();
        let mut events: Vec<&'static str> = Vec::new();
        let m = install(entry, None, &http, &server.uri(), false, &mut |ev| {
            use crate::engine::events::ProgressEvent as Ev;
            // The download's running count and the other live-only steps.
            if ev.is_live_only() {
                return;
            }
            let name = match ev {
                Ev::RuntimeDownloadStarted { .. } => "started",
                Ev::ToolProvisioned { .. } => "provisioned",
                _ => "other",
            };
            events.push(name);
        })
        .await
        .unwrap();
        assert_eq!(m.version, "20260125");
        assert_eq!(m.entry_rel, "winetricks");
        assert_eq!(m.sha256, sha256_hex(body));
        assert_eq!(events, vec!["started", "provisioned"]);
        let wt = tree_root(&m).join(&m.entry_rel);
        assert_eq!(std::fs::read(&wt).unwrap(), body);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            assert!(wt.metadata().unwrap().permissions().mode() & 0o111 != 0);
        }
        // No partial file is left behind.
        assert_eq!(std::fs::read_dir(tmp_dir()).unwrap().count(), 0);
        // Reuse: a second install must not re-download.
        let m2 = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(m2.version, "20260125");
        server.verify().await;
    }

    #[tokio::test]
    // Same env-guard-spanning-await justification as above.
    #[allow(clippy::await_holding_lock)]
    async fn tampered_pinned_file_is_refused() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let (server, entry) =
            mock_winetricks_serving(b"#!/bin/sh\n", b"tampered", "20260125", 1).await;
        let http = catalog::http_client().unwrap();
        let err = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap_err();
        assert!(matches!(err, MacAppError::RuntimeChecksumMismatch { .. }));
        assert!(installed("winetricks", None).is_none());
    }

    fn tar_xz(build: impl FnOnce(&mut tar::Builder<&mut Vec<u8>>)) -> Vec<u8> {
        use std::io::Write as _;
        let mut tar_buf = Vec::new();
        {
            let mut t = tar::Builder::new(&mut tar_buf);
            build(&mut t);
            t.finish().unwrap();
        }
        let mut xz = xz2::write::XzEncoder::new(Vec::new(), 6);
        xz.write_all(&tar_buf).unwrap();
        xz.finish().unwrap()
    }

    fn add_file(t: &mut tar::Builder<&mut Vec<u8>>, path: &str, body: &[u8], mode: u32) {
        let mut h = tar::Header::new_gnu();
        h.set_size(body.len() as u64);
        h.set_mode(mode);
        h.set_cksum();
        t.append_data(&mut h, path, body).unwrap();
    }

    fn add_symlink(t: &mut tar::Builder<&mut Vec<u8>>, path: &str, target: &str) {
        let mut h = tar::Header::new_gnu();
        h.set_entry_type(tar::EntryType::Symlink);
        h.set_size(0);
        h.set_mode(0o755);
        t.append_link(&mut h, path, target).unwrap();
    }

    fn leak(s: String) -> &'static str {
        Box::leak(s.into_boxed_str())
    }

    #[tokio::test]
    async fn winecx26_with_frameworks_round_trip() {
        engine_with_frameworks_round_trip("winecx26").await;
    }

    #[tokio::test]
    async fn winecx_with_frameworks_round_trip() {
        engine_with_frameworks_round_trip("winecx").await;
    }

    // The env guard must span install's awaits: GOGO_HOME is read throughout.
    // Safe: the test runtime is single-threaded and no other task touches env.
    #[allow(clippy::await_holding_lock)]
    async fn engine_with_frameworks_round_trip(id: &'static str) {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        // A Sikarugir-style engine archive (`wswine.bundle/…`) …
        let engine = tar_xz(|t| {
            add_file(
                t,
                "wswine.bundle/bin/wine",
                b"#!/bin/sh\necho 'wine-9.0 (SikarugirCX 24.0.7)'\n",
                0o755,
            );
            add_file(
                t,
                "wswine.bundle/bin/wineserver",
                b"#!/bin/sh\necho 'Wine 9.0'\n",
                0o755,
            );
            add_file(t, "wswine.bundle/version", b"WineCX 24.0.7\n", 0o644);
        });
        // … and a Template whose Frameworks/ holds dylibs, a symlink, and
        // things that must be left out.
        let fw_dir = "Template-1.0.31.app/Contents/Frameworks";
        let template = tar_xz(|t| {
            add_file(t, &format!("{fw_dir}/libinotify.0.dylib"), b"ino", 0o755);
            add_file(t, &format!("{fw_dir}/libfreetype.6.dylib"), b"ft", 0o755);
            add_symlink(
                t,
                &format!("{fw_dir}/libfreetype.dylib"),
                "libfreetype.6.dylib",
            );
            add_file(t, &format!("{fw_dir}/libunknown.1.dylib"), b"?", 0o755);
            add_file(t, &format!("{fw_dir}/libMVK.dylib"), b"mvk", 0o755);
            add_file(t, &format!("{fw_dir}/README"), b"no", 0o644);
            add_file(
                t,
                &format!("{fw_dir}/GStreamer.framework/Versions/1.0/lib/libgst.dylib"),
                b"no",
                0o755,
            );
            add_file(
                t,
                "Template-1.0.31.app/Contents/MacOS/Sikarugir",
                b"no",
                0o755,
            );
        });

        let server = wiremock::MockServer::start().await;
        for (repo, name, body) in [
            (
                "Sikarugir-App/Engines",
                "WS12WineCX24.0.7_7.tar.xz",
                &engine,
            ),
            (
                "Sikarugir-App/Template",
                "Template-1.0.31.tar.xz",
                &template,
            ),
        ] {
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path(format!(
                    "/repos/{repo}/releases/tags/v1.0"
                )))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(
                    serde_json::json!({
                        "tag_name": "v1.0", "prerelease": false,
                        "published_at": "2024-10-03T20:04:52Z",
                        "assets": [{
                            "name": name,
                            "size": body.len(),
                            "browser_download_url": format!("{}/dl/{name}", server.uri()),
                            "digest": format!("sha256:{}", sha256_hex(body)),
                        }],
                    }),
                ))
                .mount(&server)
                .await;
            wiremock::Mock::given(wiremock::matchers::method("GET"))
                .and(wiremock::matchers::path(format!("/dl/{name}")))
                .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(body.clone()))
                .expect(1)
                .mount(&server)
                .await;
        }
        let pin = |repo, asset, version, body: &[u8]| catalog::PinnedAsset {
            repo,
            tag: "v1.0",
            asset,
            version,
            sha256: leak(sha256_hex(body)),
        };
        let real = catalog::find(id).unwrap();
        let entry: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
            id,
            os: &[catalog::Os::Macos],
            kind: catalog::Kind::Wine,
            status: Status::Available,
            discovery: Some(catalog::Discovery::Pinned(pin(
                "Sikarugir-App/Engines",
                "WS12WineCX24.0.7_7.tar.xz",
                "24.0.7_7",
                &engine,
            ))),
            license: real.license,
            redistributable: true,
            min_macos: None,
            arch: real.arch,
            vendor_signed: false,
            note: "test",
            frameworks: Some(catalog::FrameworksSet {
                asset: pin(
                    "Sikarugir-App/Template",
                    "Template-1.0.31.tar.xz",
                    "1.0.31",
                    &template,
                ),
                dir: fw_dir,
                notices: real.frameworks.as_ref().unwrap().notices,
            }),
        }));
        let http = catalog::http_client().unwrap();

        let m = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap();
        assert_eq!(m.version, "24.0.7_7");
        assert_eq!(m.entry_rel, "engine/bin/wine");
        assert_eq!(m.sha256, sha256_hex(&engine));
        // Design 16 decision 6: `runtimes/<id>/<ver>/{engine,Frameworks}`.
        let root = tree_root(&m);
        assert_eq!(root, runtimes_dir().join(id).join("24.0.7_7"));
        assert!(root.join("engine/bin/wineserver").is_file());
        assert!(root.join("engine/version").is_file());
        assert!(!root.join("wswine.bundle").exists());
        let mut fw: Vec<String> = std::fs::read_dir(root.join("Frameworks"))
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        fw.sort();
        // #1194: the Vulkan driver file, for the engine that gets one only.
        let mut want = vec![
            "libMVK.dylib",
            "libfreetype.6.dylib",
            "libfreetype.dylib",
            "libinotify.0.dylib",
            "libunknown.1.dylib",
        ];
        if id == "winecx26" {
            want.insert(0, "MoltenVK_icd.json");
        }
        assert_eq!(fw, want);
        let link = root.join("Frameworks/libfreetype.dylib");
        assert_eq!(
            std::fs::read_link(&link).unwrap(),
            Path::new("libfreetype.6.dylib")
        );
        // The engine finds its closure there.
        assert_eq!(
            super::super::runtime::frameworks_for(&root.join(&m.entry_rel)),
            Some(root.join("Frameworks"))
        );
        // Licence notes per dylib, with a visible gap for unknown ones.
        let notices = std::fs::read_to_string(root.join("NOTICES.txt")).unwrap();
        assert!(notices.contains("LGPL-2.1"), "{notices}");
        assert!(
            notices.contains("libfreetype.6.dylib: FreeType"),
            "{notices}"
        );
        assert!(notices.contains("libinotify.0.dylib: libinotify-kqueue — MIT"));
        assert!(notices.contains("libunknown.1.dylib: licence not catalogued"));
        assert!(!notices.contains("MoltenVK_icd.json"), "{notices}");
        assert!(!runtimes_dir().join(format!(".tmp/{id}-24.0.7_7")).exists());

        // Reuse: a second install downloads nothing (each asset expects 1 hit).
        install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap();
        server.verify().await;
    }

    // As above: the env guard spans install's awaits on a single thread.
    #[allow(clippy::await_holding_lock)]
    #[tokio::test]
    async fn d3dmetal_installs_from_the_template_subdir_on_consent_and_derives() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let sub = catalog::D3DMETAL_SUBDIR;
        let template = tar_xz(|t| {
            add_file(
                t,
                "Template-1.0.31.app/Contents/Frameworks/libz.1.dylib",
                b"z",
                0o755,
            );
            add_file(t, &format!("{sub}/License.rtf"), b"EA18380", 0o644);
            add_file(t, &format!("{sub}/Acknowledgements.rtf"), b"ack", 0o644);
            add_file(
                t,
                &format!("{sub}/wine/x86_64-unix/d3d12.so"),
                b"d3d12",
                0o755,
            );
            // As in the Template: the unix libs are links into external/.
            add_symlink(
                t,
                &format!("{sub}/wine/x86_64-unix/d3d11.so"),
                "../../external/libd3dshared.dylib",
            );
            add_file(
                t,
                &format!("{sub}/wine/x86_64-windows/d3d11.dll"),
                b"gptk-64",
                0o644,
            );
            add_file(
                t,
                &format!("{sub}/external/libd3dshared.dylib"),
                b"shared",
                0o755,
            );
            let fw = format!("{sub}/external/D3DMetal.framework");
            add_file(t, &format!("{fw}/Versions/A/D3DMetal"), b"metal", 0o755);
            add_symlink(t, &format!("{fw}/Versions/Current"), "A");
            add_symlink(t, &format!("{fw}/D3DMetal"), "Versions/Current/D3DMetal");
            add_file(
                t,
                "Template-1.0.31.app/Contents/SharedSupport/renderer/dxmt/LICENSE",
                b"no",
                0o644,
            );
        });
        let server = wiremock::MockServer::start().await;
        let name = "Template-1.0.31.tar.xz";
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Sikarugir-App/Template/releases/tags/v1.0",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tag_name": "v1.0", "prerelease": false,
                    "published_at": "2026-10-17T13:10:02Z",
                    "assets": [{
                        "name": name,
                        "size": template.len(),
                        "browser_download_url": format!("{}/dl/{name}", server.uri()),
                        "digest": format!("sha256:{}", sha256_hex(&template)),
                    }],
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(format!("/dl/{name}")))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(template.clone()))
            .expect(1)
            .mount(&server)
            .await;
        let real = catalog::find("d3dmetal").unwrap();
        let entry: &'static CatalogEntry = Box::leak(Box::new(CatalogEntry {
            id: "d3dmetal",
            os: &[catalog::Os::Macos],
            kind: catalog::Kind::Renderer {
                payload: "d3d12.so",
                overlay: true,
                subdir: Some(sub),
                notice: Some(catalog::D3DMETAL_NOTICE),
            },
            status: Status::ConsentRequired,
            discovery: Some(catalog::Discovery::Pinned(catalog::PinnedAsset {
                repo: "Sikarugir-App/Template",
                tag: "v1.0",
                asset: name,
                version: "4.0b4",
                sha256: leak(sha256_hex(&template)),
            })),
            license: real.license,
            redistributable: false,
            min_macos: None,
            arch: real.arch,
            vendor_signed: false,
            note: "test",
            frameworks: None,
        }));
        let http = catalog::http_client().unwrap();

        // No consent: refused before any download, naming the config key.
        let err = install(entry, None, &http, &server.uri(), false, &mut |_| {})
            .await
            .unwrap_err()
            .to_string();
        assert!(err.contains("[mac_app] d3dmetal"), "{err}");
        let m = install(entry, None, &http, &server.uri(), true, &mut |_| {})
            .await
            .unwrap();
        server.verify().await;
        assert_eq!(m.version, "4.0b4");
        assert_eq!(m.entry_rel, "wine/x86_64-unix/d3d12.so");
        let r = tree_root(&m);
        assert_eq!(r, renderers_dir().join("d3dmetal/4.0b4/x86_64"));
        // Only the kit: Apple's files kept, nothing else from the Template.
        assert!(r.join("License.rtf").is_file() && r.join("Acknowledgements.rtf").is_file());
        assert!(!r.join("Template-1.0.31.app").exists() && !r.join("libz.1.dylib").exists());
        assert_eq!(
            std::fs::read_link(r.join("external/D3DMetal.framework/Versions/Current")).unwrap(),
            Path::new("A")
        );
        let notices = std::fs::read_to_string(r.join("NOTICES.txt")).unwrap();
        assert!(
            notices.contains("EA18380") && notices.contains("Apple Inc."),
            "{notices}"
        );

        // Derived from a CX-layout base: wine dirs over lib/wine, the host
        // libs in lib/external where the unix-lib links resolve, symlinks
        // kept.
        let base = self::entry("winecx", "24.0.7_7", "engine/bin/wine");
        let root = tree_root(&base);
        write_exec(
            &root.join("engine/bin/wine"),
            "#!/bin/sh\necho 'wine-9.0 (SikarugirCX 24.0.7)'\n",
        );
        let lib = root.join("engine/lib/wine");
        std::fs::create_dir_all(lib.join("x86_64-windows")).unwrap();
        std::fs::write(lib.join("x86_64-windows/d3d11.dll"), "wined3d-64").unwrap();
        std::fs::create_dir_all(lib.join("x86_64-unix")).unwrap();
        save_manifest(std::slice::from_ref(&base)).unwrap();
        let d = derive(&base, &m).unwrap();
        assert_eq!(d.version, "24.0.7_7+d3dmetal-4.0b4");
        let dunix = tree_root(&d).join("engine/lib/wine/x86_64-unix");
        let dext = tree_root(&d).join("engine/lib/external");
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        // The link resolves (the 2026-10-23 host pass failed on a dangling one).
        assert!(dunix.join("d3d11.so").is_symlink());
        assert_eq!(read(dunix.join("d3d11.so")), "shared");
        assert!(!dunix.join("libd3dshared.dylib").exists());
        assert_eq!(read(dext.join("D3DMetal.framework/D3DMetal")), "metal");
        assert!(
            dext.join("D3DMetal.framework/Versions/Current")
                .is_symlink()
        );
        assert_eq!(
            read(tree_root(&d).join("engine/lib/wine/x86_64-windows/d3d11.dll")),
            "gptk-64"
        );
        assert!(!root.join("engine/lib/external").exists(), "base untouched");
        assert!(read(tree_root(&d).join("NOTICES.txt")).contains("EA18380"));
    }

    fn write_exec(path: &Path, body: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
    }

    fn entry(id: &str, version: &str, entry_rel: &str) -> ManifestEntry {
        ManifestEntry {
            id: id.into(),
            version: version.into(),
            sha256: "abc".into(),
            fetched_at: "2026-10-23T00:00:00Z".into(),
            upstream_url: "http://x".into(),
            entry_rel: entry_rel.into(),
            bytes: 1,
            path: None,
        }
    }

    #[test]
    fn derive_overlays_a_clone_and_leaves_the_base_alone() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        // A base store runtime …
        let base = entry("winecx", "24.0.7_7", "engine/bin/wine");
        let root = tree_root(&base);
        write_exec(
            &root.join("engine/bin/wine"),
            "#!/bin/sh\necho 'wine-9.0 (SikarugirCX 24.0.7)'\n",
        );
        let lib = root.join("engine/lib/wine");
        for (rel, body) in [
            ("x86_64-windows/d3d11.dll", "wined3d-64"),
            ("i386-windows/d3d11.dll", "wined3d-32"),
            ("x86_64-windows/kernel32.dll", "k32"),
            ("x86_64-unix/ntdll.so", "ntdll"),
        ] {
            std::fs::create_dir_all(lib.join(rel).parent().unwrap()).unwrap();
            std::fs::write(lib.join(rel), body).unwrap();
        }
        std::fs::create_dir_all(root.join("Frameworks")).unwrap();
        std::fs::write(root.join("Frameworks/libinotify.0.dylib"), "ino").unwrap();
        std::fs::write(root.join("NOTICES.txt"), "winecx notices\n").unwrap();
        save_manifest(std::slice::from_ref(&base)).unwrap();
        // … and DXMT as downloaded (`v0.80/<arch>-*/`).
        let dxmt = entry("dxmt", "v0.80", "v0.80/x86_64-unix/winemetal.so");
        let r = tree_root(&dxmt);
        assert_eq!(r, renderers_dir().join("dxmt/v0.80/x86_64"));
        for (rel, body) in [
            ("v0.80/x86_64-windows/d3d11.dll", "dxmt-64"),
            ("v0.80/i386-windows/d3d11.dll", "dxmt-32"),
            ("v0.80/x86_64-unix/winemetal.so", "metal"),
        ] {
            std::fs::create_dir_all(r.join(rel).parent().unwrap()).unwrap();
            std::fs::write(r.join(rel), body).unwrap();
        }
        std::fs::write(r.join("NOTICES.txt"), "dxmt LGPL\n").unwrap();
        save_renderer_manifest(std::slice::from_ref(&dxmt)).unwrap();
        assert!(installed("dxmt", Some("v0.80")).is_some());

        let m = derive(&base, &dxmt).unwrap();
        assert_eq!(m.version, "24.0.7_7+dxmt-v0.80");
        let d = tree_root(&m);
        assert_eq!(d, runtimes_dir().join("winecx/24.0.7_7+dxmt-v0.80"));
        let dlib = d.join("engine/lib/wine");
        let read = |p: PathBuf| std::fs::read_to_string(p).unwrap();
        assert_eq!(read(dlib.join("x86_64-windows/d3d11.dll")), "dxmt-64");
        assert_eq!(read(dlib.join("i386-windows/d3d11.dll")), "dxmt-32");
        assert_eq!(read(dlib.join("x86_64-unix/winemetal.so")), "metal");
        assert_eq!(read(dlib.join("x86_64-windows/kernel32.dll")), "k32");
        assert_eq!(read(dlib.join("x86_64-unix/ntdll.so")), "ntdll");
        // The base is untouched.
        assert_eq!(read(lib.join("x86_64-windows/d3d11.dll")), "wined3d-64");
        assert!(!lib.join("x86_64-unix/winemetal.so").exists());
        // Frameworks is shared by a relative link; notices carry both.
        assert_eq!(
            std::fs::read_link(d.join("Frameworks")).unwrap(),
            Path::new("../24.0.7_7/Frameworks")
        );
        assert!(d.join("Frameworks/libinotify.0.dylib").is_file());
        let notices = read(d.join("NOTICES.txt"));
        assert!(notices.contains("winecx notices") && notices.contains("dxmt LGPL"));
        assert_eq!(
            super::super::runtime::frameworks_for(&d.join(&m.entry_rel)),
            Some(d.join("Frameworks"))
        );

        // Reused, never rebuilt; unpinned lookups keep finding the base.
        std::fs::write(dlib.join("marker"), "x").unwrap();
        assert_eq!(derive(&base, &dxmt).unwrap().version, m.version);
        assert!(dlib.join("marker").is_file());
        assert_eq!(installed("winecx", None).unwrap().0.version, "24.0.7_7");
        assert!(installed("winecx", Some("24.0.7_7+dxmt-v0.80")).is_some());

        // Prune reaches both stores.
        let removed = prune(&["winecx".to_string(), "dxmt".to_string()])
            .unwrap()
            .removed;
        assert_eq!(removed.len(), 2);
        assert!(load_manifest().is_empty() && load_renderer_manifest().is_empty());
    }

    #[test]
    fn derive_needs_the_engine_layout() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let base = entry(
            "wine-staging",
            "11.18",
            "Wine Staging.app/Contents/Resources/wine/bin/wine",
        );
        let dxmt = entry("dxmt", "v0.80", "v0.80/x86_64-unix/winemetal.so");
        let err = derive(&base, &dxmt).unwrap_err();
        assert!(err.to_string().contains("{engine,Frameworks}"), "{err}");
    }

    #[test]
    fn a_vendor_signed_runtime_is_never_cloned_into_a_derived_one() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        // Even in the engine layout, GPTK stays as shipped.
        let base = entry("gptk", "3.0-3", "engine/bin/wine");
        write_exec(&tree_root(&base).join(&base.entry_rel), "#!/bin/sh\n");
        let dxmt = entry("dxmt", "v0.80", "v0.80/x86_64-unix/winemetal.so");
        let err = derive(&base, &dxmt).unwrap_err().to_string();
        assert!(err.contains("as its vendor shipped it"), "{err}");
        assert!(!runtimes_dir().join("gptk/3.0-3+dxmt-v0.80").exists());
        assert!(!tmp_dir().exists());
    }

    #[test]
    fn renderers_stored_without_the_arch_level_resolve_in_place_as_x86_64() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        // cnc-ddraw from before the renderer store (#70): the runtime
        // manifest, `runtimes/cnc-ddraw/<ver>/`.
        let ddraw = entry("cnc-ddraw", "v7.1.0.0", "ddraw.dll");
        let old = runtimes_dir().join("cnc-ddraw/v7.1.0.0");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join("ddraw.dll"), "dll").unwrap();
        save_manifest(std::slice::from_ref(&ddraw)).unwrap();
        // DXMT at `renderers/dxmt/<ver>/`, no `<arch>` level.
        let dxmt = entry("dxmt", "v0.80", "v0.80/x86_64-unix/winemetal.so");
        let flat = renderers_dir().join("dxmt/v0.80");
        write_exec(&flat.join(&dxmt.entry_rel), "metal");
        save_renderer_manifest(std::slice::from_ref(&dxmt)).unwrap();

        assert_eq!(installed("cnc-ddraw", None).unwrap().1, old);
        assert_eq!(installed("dxmt", Some("v0.80")).unwrap().1, flat);
        // Nothing moved; a fresh install still goes to the arch level, and
        // then wins over the old copy.
        assert!(old.join("ddraw.dll").is_file());
        assert_eq!(store_root(&dxmt), renderers_dir().join("dxmt/v0.80/x86_64"));
        write_exec(&store_root(&dxmt).join(&dxmt.entry_rel), "metal");
        assert_eq!(tree_root(&dxmt), store_root(&dxmt));
        // A runtime is never looked up anywhere else.
        assert_eq!(installed("winecx", None), None);
    }

    #[test]
    fn manifest_round_trip() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        assert!(load_manifest().is_empty());
        let m = ManifestEntry {
            id: "wine-staging".into(),
            version: "11.18".into(),
            sha256: "abc".into(),
            fetched_at: "2026-10-19T00:00:00Z".into(),
            upstream_url: "http://x".into(),
            entry_rel: "bin/wine".into(),
            bytes: 1,
            path: None,
        };
        save_manifest(std::slice::from_ref(&m)).unwrap();
        assert_eq!(load_manifest(), vec![m]);
    }

    #[test]
    fn locate_bare_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let bin = tmp.path().join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        let wine = bin.join("wine64");
        std::fs::write(&wine, "#!/bin/sh\necho wine-9.0-fake\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&wine, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        let (found, version) = locate_and_probe(tmp.path()).unwrap();
        assert_eq!(found, wine);
        assert_eq!(version, "wine-9.0-fake");
    }

    /// Store entries for `winecx` at `versions` (oldest first, so the last
    /// one is the newest), each with its tree on disk.
    fn winecx_versions(versions: &[&str]) {
        let mut all = Vec::new();
        for (i, v) in versions.iter().enumerate() {
            let mut m = entry("winecx", v, "engine/bin/wine");
            m.fetched_at = format!("2026-10-{:02}T00:00:00Z", i + 1);
            let wine = tree_root(&m).join(&m.entry_rel);
            std::fs::create_dir_all(wine.parent().unwrap()).unwrap();
            std::fs::write(&wine, "#!/bin/sh\n").unwrap();
            all.push(m);
        }
        save_manifest(&all).unwrap();
    }

    fn game_uses(gogid: &str, runtime: &str) {
        let dir = super::super::launch::games_dir().join(gogid);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            dir.join("state.toml"),
            format!(
                "schema = 1\ngogid = \"{gogid}\"\nbundle = \"/x.app\"\n\
                 runtime = \"{runtime}\"\nrenderer = \"wined3d\"\nstamp = \"s\"\n\
                 gogo_version = \"0\"\n"
            ),
        )
        .unwrap();
    }

    fn versions() -> Vec<String> {
        let mut v: Vec<String> = load_manifest().into_iter().map(|m| m.version).collect();
        v.sort();
        v
    }

    #[test]
    fn prune_keeps_what_games_and_l4_files_reference() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        winecx_versions(&["1", "1+dxmt-v0.80", "2", "3"]);
        // A derived runtime is a use of its base; L4 counts like state.toml.
        game_uses("1207659013", "winecx/1+dxmt-v0.80");
        super::super::compat::set_user_keys("1435582019", &[("runtime", Some("winecx/2"))])
            .unwrap();

        let out = prune(&["winecx".into(), "winecx/1".into(), "winecx/2".into()]).unwrap();
        assert!(out.removed.is_empty(), "{:?}", out.removed);
        let kept: Vec<(&str, Vec<&str>)> = out
            .kept
            .iter()
            .map(|(t, u)| (t.as_str(), u.iter().map(|r| r.gogid.as_str()).collect()))
            .collect();
        assert_eq!(
            kept,
            [
                ("winecx", vec!["1207659013", "1435582019"]),
                ("winecx/1", vec!["1207659013"]),
                ("winecx/2", vec!["1435582019"]),
            ]
        );

        // Unreferenced: the derived runtime alone, then the base with it.
        game_uses("1207659013", "winecx/1");
        let out = prune(&["winecx/1+dxmt-v0.80".into(), "winecx/3".into()]).unwrap();
        assert_eq!(
            out.removed,
            [
                runtimes_dir().join("winecx/1+dxmt-v0.80"),
                runtimes_dir().join("winecx/3")
            ]
        );
        assert_eq!(versions(), ["1", "2"]);
        // A version-less L4 reference uses the newest base.
        super::super::compat::set_user_keys("1435582019", &[("runtime", Some("winecx"))]).unwrap();
        assert_eq!(prune(&["winecx/2".into()]).unwrap().kept.len(), 1);
        super::super::compat::set_user_keys("1435582019", &[("runtime", None)]).unwrap();
        assert_eq!(prune(&["winecx/2".into()]).unwrap().removed.len(), 1);
        assert_eq!(versions(), ["1"]);
    }

    #[test]
    fn pruning_a_renderer_takes_the_runtimes_built_with_it() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        winecx_versions(&["1", "1+dxmt-v0.80", "1+dxmt-v0.90"]);
        game_uses("1207659013", "winecx/1+dxmt-v0.90");
        assert_eq!(users_of("winecx"), ["1207659013"]);
        assert!(users_of("dxmt").is_empty());

        // One renderer version: only the runtime made with that version.
        let out = prune(&["dxmt/v0.80".into()]).unwrap();
        assert_eq!(out.removed, [runtimes_dir().join("winecx/1+dxmt-v0.80")]);
        // Every version: a runtime a game still runs on stays.
        let out = prune(&["dxmt".into()]).unwrap();
        assert!(out.removed.is_empty(), "{:?}", out.removed);
        assert_eq!(out.kept[0].0, "winecx/1+dxmt-v0.90");
        assert_eq!(versions(), ["1", "1+dxmt-v0.90"]);
    }

    #[test]
    fn a_sweep_keeps_rollback_pins_only_for_used_ids() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let targets = || sweep().targets;

        // Nothing uses winecx: every version goes, derived ones too.
        winecx_versions(&["1", "1+dxmt-v0.80", "2", "3"]);
        assert_eq!(
            targets(),
            ["winecx/1", "winecx/1+dxmt-v0.80", "winecx/2", "winecx/3"]
        );
        prune(&targets()).unwrap();
        assert!(versions().is_empty());

        // A game uses it: N and N-1 stay, N-2 and unused derived ones go.
        winecx_versions(&["1", "1+dxmt-v0.80", "2", "2+dxmt-v0.80", "3"]);
        game_uses("1207659013", "winecx/3");
        let plan = sweep();
        assert_eq!(
            plan.targets,
            ["winecx/1", "winecx/1+dxmt-v0.80", "winecx/2+dxmt-v0.80"]
        );
        assert_eq!(
            plan.kept
                .iter()
                .map(|(t, _)| t.as_str())
                .collect::<Vec<_>>(),
            ["winecx/2", "winecx/3"]
        );
        prune(&plan.targets).unwrap();
        assert_eq!(versions(), ["2", "3"]);

        // A game on N-2 keeps it: prune refuses what's referenced.
        winecx_versions(&["1", "2", "3"]);
        game_uses("1207659013", "winecx/1");
        let out = prune(&targets()).unwrap();
        assert!(out.removed.is_empty());
        assert_eq!(out.kept[0].0, "winecx/1");
        assert_eq!(versions(), ["1", "2", "3"]);
    }

    #[test]
    fn a_sweep_keeps_the_newest_default_runtime() {
        let home = tempfile::tempdir().unwrap();
        let _g = env_home(home.path());
        let mut all = Vec::new();
        for (i, v) in ["26.1", "26.3"].iter().enumerate() {
            let mut m = entry(catalog::DEFAULT_RUNTIME, v, "engine/bin/wine");
            m.fetched_at = format!("2026-10-{:02}T00:00:00Z", i + 1);
            all.push(m);
        }
        save_manifest(&all).unwrap();
        let plan = sweep();
        assert_eq!(plan.targets, [format!("{}/26.1", catalog::DEFAULT_RUNTIME)]);
        assert_eq!(plan.kept[0].0, format!("{}/26.3", catalog::DEFAULT_RUNTIME));
    }
}

#[cfg(test)]
mod progress_tests {
    use super::*;

    /// A download's count (#420): a bounded number of events however many
    /// chunks arrive, the last one the whole size, then its end.
    #[tokio::test]
    async fn a_download_counts_its_bytes_and_ends() {
        let body = vec![7u8; 3 << 20];
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_bytes(body.clone()))
            .mount(&server)
            .await;
        let rel = catalog::RemoteRelease {
            tag: "t".into(),
            asset_name: "x.bin".into(),
            asset_url: format!("{}/x.bin", server.uri()),
            size: body.len() as u64,
            sha256: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("x.part");
        let mut events = Vec::new();
        download_verified(&reqwest::Client::new(), &rel, &part, "x", &mut |e| {
            events.push(e.clone())
        })
        .await
        .unwrap();
        let counts: Vec<u64> = events
            .iter()
            .filter_map(|e| match e {
                ProgressEvent::WorkProgress {
                    step,
                    bytes,
                    bytes_total,
                    ..
                } => {
                    assert_eq!(step, "downloading x.bin");
                    assert_eq!(*bytes_total, Some(rel.size));
                    *bytes
                }
                _ => None,
            })
            .collect();
        assert_eq!(counts.first(), Some(&0));
        assert_eq!(counts.last(), Some(&rel.size), "{counts:?}");
        assert!(counts.windows(2).all(|w| w[0] < w[1]), "{counts:?}");
        // A local server sends it all in well under a second.
        assert!(counts.len() <= 12, "{counts:?}");
        let done = events
            .iter()
            .position(
                |e| matches!(e, ProgressEvent::WorkDone { step } if step == "downloading x.bin"),
            )
            .unwrap();
        let last_count = events
            .iter()
            .rposition(|e| matches!(e, ProgressEvent::WorkProgress { .. }))
            .unwrap();
        assert!(last_count < done);
    }
}
