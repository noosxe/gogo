//! Checking downloaded files against GOG's checksum documents and fetching again those
//! that differ (`gogo verify [--fix]`, design 03 §1), for the CLI and the GUI alike.
//! Only the offline-installer downloads in the install records are covered.

use std::sync::Arc;

use super::select::Filters;
use super::task::FileTask;
use crate::app::AppContext;
use crate::gog::catalog::{Downloads, Product};
use crate::gog::checksum::{self, ChecksumDoc};
use crate::state::records::InstallRecord;

/// The record's document as the verify-cache has it (A5): no network.
pub fn cached_checksum(record: &InstallRecord) -> Option<ChecksumDoc> {
    crate::state::cache::load_checksum(record.product_id, record.dlc_id, &record.file_id)
        .and_then(|xml| checksum::parse(&xml).ok())
}

/// Fetch a record's checksum doc from the API (via the cached product's
/// downlink), refreshing the A5 verify-cache. `None` = not resolvable now.
pub async fn fetch_checksum(
    http: &reqwest::Client,
    token: &str,
    record: &InstallRecord,
) -> Option<ChecksumDoc> {
    let product = crate::state::cache::load_product(record.product_id)
        .ok()
        .flatten()?;
    let scopes: Vec<&Downloads> = match record.dlc_id {
        None => product.downloads.iter().collect(),
        Some(dlc) => product
            .expanded_dlcs
            .iter()
            .find(|d| d.id == dlc)
            .map(|d| d.downloads.iter())
            .into_iter()
            .flatten()
            .collect(),
    };
    let downlink = scopes.iter().find_map(|downloads| {
        downloads
            .installers
            .iter()
            .chain(&downloads.patches)
            .chain(&downloads.bonus_content)
            .chain(&downloads.language_packs)
            .find(|e| e.id == record.file_id || e.files.iter().any(|f| f.id == record.file_id))?
            .files
            .iter()
            .find(|f| f.id == record.file_id)
            .map(|f| f.downlink.clone())
    })?;
    let dl = crate::gog::downlink::resolve(http, token, &downlink)
        .await
        .ok()?;
    let raw = checksum::fetch_raw(http, &dl.checksum).await.ok()?;
    let _ =
        crate::state::cache::save_checksum(record.product_id, record.dlc_id, &record.file_id, &raw);
    checksum::parse(&raw).ok()
}

/// Whether `task` fetches the file of `record`.
pub fn is_task_of(task: &FileTask, record: &InstallRecord) -> bool {
    record.product_id == task.product_id
        && record.dlc_id == task.dlc_id
        && record.file_id == task.file.id
}

/// The tasks that download the `failed` files again, from their `products` as the
/// catalog lists them now. A file the catalog no longer lists (or lists only in
/// another language than the configured one) has no task.
pub async fn repair_tasks(
    ctx: &Arc<AppContext>,
    products: &[Product],
    failed: &[InstallRecord],
) -> Vec<FileTask> {
    let filters = Filters {
        os: None,
        language: Some(ctx.cfg.gog.language.clone()),
        kinds: Vec::new(),
        // Corrupt DLC files need their DLC planned too (A1: DLCs via parent).
        with_dlcs: true,
        only_dlcs: None,
    };
    // force=true: bypass the present-skip so the corrupt file is replaced.
    super::plan(ctx, products, &filters, true)
        .await
        .into_iter()
        .filter(|t| failed.iter().any(|r| is_task_of(t, r)))
        .collect()
}
