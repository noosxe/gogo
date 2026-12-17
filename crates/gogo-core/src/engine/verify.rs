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

/// The record's document as the verify-cache has it (A5): no network. One that names
/// another file than the record's is none: it is another file's document (swapped
/// while the folder was open to others) or one for a newer version.
pub fn cached_checksum(record: &InstallRecord) -> Option<ChecksumDoc> {
    let xml =
        crate::state::cache::load_checksum(record.product_id, record.dlc_id, &record.file_id)?;
    let doc = checksum::parse(&xml)
        .ok()
        .filter(|doc| names_the_file(doc, record))?;
    // One saved by an earlier gogo has no note and is found by name only. When the
    // record has a file name and the document names that very file, it is the record's
    // own document: keep it with the note (`verify --rebuild` and `--path` read the
    // documents that have one). With no file name to compare, nothing was checked.
    let compared = record
        .path
        .file_name()
        .is_some_and(|file| file == doc.name.as_str());
    if compared && !crate::state::cache::is_stamped(&xml) {
        let _ = crate::state::cache::save_checksum(
            record.product_id,
            record.dlc_id,
            &record.file_id,
            &xml,
        );
    }
    Some(doc)
}

/// The document names the file the record is for (a record with no file name has
/// nothing to compare).
fn names_the_file(doc: &ChecksumDoc, record: &InstallRecord) -> bool {
    record
        .path
        .file_name()
        .is_none_or(|file| file == doc.name.as_str())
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
        .inspect_err(|e| {
            if matches!(e, crate::gog::error::ApiError::UntrustedUrl(_)) {
                tracing::warn!("{e}");
            }
        })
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::cache::{checksum_path, checksums, save_checksum};

    fn record(file_id: &str, name: &str) -> InstallRecord {
        serde_json::from_value(serde_json::json!({
            "product_id": 7, "product_title": null, "file_id": file_id,
            "entry_id": file_id, "kind": "installer", "version": null, "build_id": null,
            "size": 1, "path": format!("Game/{name}"), "installed_at": ""
        }))
        .unwrap()
    }

    #[test]
    fn swapped_documents_are_not_taken_for_each_others_files() {
        let dir = crate::test_util::private_tmp();
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        let (a, b) = (record("a", "a.bin"), record("b", "b.bin"));
        for (id, name) in [("a", "a.bin"), ("b", "b.bin")] {
            let xml = format!(r#"<file name="{name}" available="1" total_size="1"></file>"#);
            save_checksum(7, None, id, &xml).unwrap();
        }
        assert_eq!(cached_checksum(&a).unwrap().name, "a.bin");
        assert_eq!(cached_checksum(&b).unwrap().name, "b.bin");
        let (one, other) = (checksum_path(7, None, "a"), checksum_path(7, None, "b"));
        let aside = one.with_extension("aside");
        std::fs::rename(&one, &aside).unwrap();
        std::fs::rename(&other, &one).unwrap();
        std::fs::rename(&aside, &other).unwrap();
        assert!(cached_checksum(&a).is_none());
        assert!(cached_checksum(&b).is_none());
        // SAFETY: see above.
        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    #[test]
    fn a_document_without_a_note_is_kept_with_one_and_one_with_another_note_is_not_used() {
        let dir = crate::test_util::private_tmp();
        let _guard = crate::test_util::env_lock();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        let (a, b) = (record("a", "a.bin"), record("b", "a.bin"));
        let xml = r#"<file name="a.bin" available="1" total_size="1"></file>"#;
        // Saved by an earlier gogo: no note, not in the index.
        std::fs::create_dir_all(checksum_path(7, None, "a").parent().unwrap()).unwrap();
        std::fs::write(checksum_path(7, None, "a"), xml).unwrap();
        assert_eq!(checksums().count(), 0);
        // Verifying the record finds it by its file name and keeps it with the note.
        assert_eq!(cached_checksum(&a).unwrap().name, "a.bin");
        assert_eq!(checksums().count(), 1);
        // A document that says it belongs to another name is not used, though the
        // file name it holds is the record's.
        save_checksum(7, None, "a", xml).unwrap();
        std::fs::copy(checksum_path(7, None, "a"), checksum_path(7, None, "b")).unwrap();
        assert!(cached_checksum(&b).is_none());
        // A record with no file name compared nothing: its document is not stamped.
        let mut nameless = record("a", "a.bin");
        nameless.path = std::path::PathBuf::from("/");
        assert!(nameless.path.file_name().is_none());
        std::fs::write(checksum_path(7, None, "a"), xml).unwrap();
        assert!(cached_checksum(&nameless).is_some());
        assert_eq!(checksums().count(), 0);
        // SAFETY: see above.
        unsafe { std::env::remove_var("GOGO_HOME") };
    }
}
