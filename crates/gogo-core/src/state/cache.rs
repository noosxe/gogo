//! Catalog cache files (`docs/design/06` §3): one product JSON per id under the cache
//! dir, plus the verify-cache of checksum XMLs. Contains no secrets.
//!
//! I/O never goes by pathname (`docs/design/06` §2): the cache dir is walked and
//! vetted as [`PrivateDir::open_cache`] does, its subfolders are opened through that
//! handle and files by name in those. A folder of the user's that others can write is
//! closed to them first; one that can't be trusted gives misses (said once) and fails
//! writes with how to put it right.
//!
//! Review A5: the verify-cache is keyed `{product_id}-{dlc_id|base}-{file_id}.xml` —
//! exactly like `InstallRecord` identity — so a DLC file and a base-game file can
//! never collide.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

use crate::gog::catalog::Product;
use crate::state::PrivateDir;
use crate::state::store::unsaid;

const PRODUCTS: &str = "products";
const VERIFY: &str = "verify-cache";

/// The most read of one cache file.
const MAX_BYTES: usize = 64 * 1024 * 1024;

/// Cache base dir (`docs/design/06` §1; `GOGO_HOME` flattens).
pub fn cache_dir() -> PathBuf {
    if let Some(home) = crate::state::gogo_home() {
        return PathBuf::from(home).join("cache");
    }
    dirs::cache_dir()
        .map(|d| d.join("gogo"))
        .unwrap_or_else(|| PathBuf::from(".gogo-cache"))
}

/// The cache folder at `path`: its parent is walked and vetted as a cache dir, and
/// the folder is opened through that handle, never through a link. `None` when it is
/// not there and `create` is off.
pub fn open_folder(path: &Path, create: bool) -> anyhow::Result<Option<PrivateDir>> {
    let (Some(parent), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
    else {
        anyhow::bail!("{} is not a folder in a cache", path.display());
    };
    match PrivateDir::open_cache(parent, create)? {
        Some(root) => root.sub(name, create),
        None => Ok(None),
    }
}

/// [`open_folder`] for a reader: a folder that can't be used is a miss, and why is
/// said once.
pub fn folder_to_read(path: &Path) -> Option<PrivateDir> {
    or_miss(open_folder(path, false))
}

/// [`folder_to_read`] for the folder `sub` of the cache folder at `path`.
pub fn subfolder_to_read(path: &Path, sub: &str) -> Option<PrivateDir> {
    or_miss(open_folder(path, false).and_then(|d| match d {
        Some(d) => d.sub(sub, false),
        None => Ok(None),
    }))
}

/// A folder that can't be used is a miss, and why is said once.
fn or_miss(opened: anyhow::Result<Option<PrivateDir>>) -> Option<PrivateDir> {
    opened.unwrap_or_else(|e| {
        let why = format!("{e:#}");
        if unsaid(&format!("read: {why}")) {
            tracing::warn!("the cache is not used: {why}");
        }
        None
    })
}

/// Whether `e`, of a failed cache write, is one not reported yet in this process: a
/// folder that is refused fails every write the same way, and once is enough.
pub fn first_report(e: &anyhow::Error) -> bool {
    unsaid(&format!("write: {e:#}"))
}

/// The file `name` of the cache's `folder`, `None` when there is none.
fn read(folder: &str, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
    super::folder::single_name(name)?;
    match folder_to_read(&cache_dir().join(folder)) {
        Some(dir) => read_in(&dir, name),
        None => Ok(None),
    }
}

/// The file `name` of the cache folder `dir`.
fn read_in(dir: &PrivateDir, name: &str) -> anyhow::Result<Option<Vec<u8>>> {
    let raw = dir.read_head(name, MAX_BYTES + 1)?;
    anyhow::ensure!(
        raw.as_ref().is_none_or(|r| r.len() <= MAX_BYTES),
        "{} is larger than {MAX_BYTES} bytes",
        dir.shown().join(name).display()
    );
    Ok(raw)
}

/// Cache path for one product (`<cache>/products/<id>.json`).
pub fn product_path(product_id: u64) -> PathBuf {
    cache_dir().join(PRODUCTS).join(product_name(product_id))
}

fn product_name(product_id: u64) -> String {
    format!("{product_id}.json")
}

/// When the cached product was written (its age counts from then), if there is one.
pub fn product_age(product_id: u64) -> Option<SystemTime> {
    folder_to_read(&cache_dir().join(PRODUCTS))?.modified(&product_name(product_id))
}

/// Read cached product JSON, if any. One that is another product's (files swapped
/// while the folder was open to others) is none.
pub fn load_product(product_id: u64) -> anyhow::Result<Option<Product>> {
    match read(PRODUCTS, &product_name(product_id))? {
        Some(raw) => {
            Ok(serde_json::from_slice::<Option<Product>>(&raw)?.filter(|p| p.id == product_id))
        }
        None => Ok(None),
    }
}

/// [`load_product`] for readers that need the product kind (`list`, `search`): an
/// entry written before `game_type` existed counts as a miss, so it is refetched
/// once and rewritten with it (design 17 §6). Read errors are misses too.
pub fn load_typed_product(product_id: u64) -> Option<Product> {
    load_product(product_id)
        .ok()
        .flatten()
        .filter(|p| p.game_type.is_some())
}

/// Write product JSON atomically after a successful batch fetch.
pub fn save_product(product: &Product) -> anyhow::Result<()> {
    write(
        PRODUCTS,
        &product_name(product.id),
        &serde_json::to_string(product)?,
    )
}

/// [`save_product`] for an answer that GOG was `asked` for at that time, unless the entry
/// there is newer or has something that this one lacks. Whether it was written.
pub fn refresh_product(product: &Product, asked: SystemTime) -> anyhow::Result<bool> {
    let installers = |p: &Product| {
        p.downloads
            .as_ref()
            .is_some_and(|d| !d.installers.is_empty())
    };
    let poorer = |had: Product| {
        (installers(&had) && !installers(product))
            || (had.title.is_some() && product.title.is_none())
            || (had.game_type.is_some() && product.game_type.is_none())
            || (!had.expanded_dlcs.is_empty() && product.expanded_dlcs.is_empty())
    };
    if product_age(product.id).is_some_and(|at| at > asked)
        || load_product(product.id).ok().flatten().is_some_and(poorer)
    {
        return Ok(false);
    }
    save_product(product).map(|()| true)
}

/// Verify-cache path for one file's checksum XML (A5 keying).
pub fn checksum_path(product_id: u64, dlc_id: Option<u64>, file_id: &str) -> PathBuf {
    cache_dir()
        .join(VERIFY)
        .join(checksum_name(product_id, dlc_id, file_id))
}

fn checksum_name(product_id: u64, dlc_id: Option<u64>, file_id: &str) -> String {
    format!(
        "{product_id}-{}-{file_id}.xml",
        crate::state::records::InstallRecord::dlc_key(dlc_id)
    )
}

/// Every cached checksum XML, by file name. The folder is opened once.
pub fn checksums() -> impl Iterator<Item = (String, String)> {
    let dir = folder_to_read(&cache_dir().join(VERIFY));
    let mut names = dir
        .as_ref()
        .and_then(|d| d.names().ok())
        .unwrap_or_default();
    // A write's temp file starts with a dot.
    names.retain(|n| n.ends_with(".xml") && !n.starts_with('.'));
    names.into_iter().filter_map(move |name| {
        let xml = String::from_utf8(read_in(dir.as_ref()?, &name).ok()??).ok()?;
        // Only a document that says it was saved under this name: one without the
        // note (saved by an earlier gogo) or with another name's can't be tied to
        // its ids, so it is a miss.
        (stamped_for(&xml) == name.strip_suffix(".xml")).then_some((name, xml))
    })
}

/// The first bytes of a cached document that say which name it was saved under:
/// `<!--gogo-cache <name without .xml>-->`, after the XML declaration if there is one.
const STAMP_OPEN: &str = "<!--gogo-cache ";
const STAMP_CLOSE: &str = "-->";
/// The most a name in the note can be: ids are numbers and a short file id.
const STAMP_MAX: usize = 256;

/// Where the note goes: after a byte-order mark, and after the XML declaration when
/// the document starts with one (nothing may come before it).
fn stamp_at(xml: &str) -> usize {
    let bom = if xml.starts_with('\u{feff}') {
        '\u{feff}'.len_utf8()
    } else {
        0
    };
    let rest = &xml[bom..];
    let lead = rest.len() - rest.trim_start_matches([' ', '\t', '\r', '\n']).len();
    if rest[lead..].starts_with("<?xml")
        && let Some(end) = rest[lead..].find("?>")
    {
        return bom + lead + end + 2;
    }
    bom
}

/// `xml` with the note for `name` (without `.xml`) in it.
fn stamped(xml: &str, stem: &str) -> String {
    let at = stamp_at(xml);
    format!(
        "{}{STAMP_OPEN}{stem}{STAMP_CLOSE}{}",
        &xml[..at],
        &xml[at..]
    )
}

/// The name in the note of `xml`, exactly as [`stamped`] writes it; `None` when there
/// is no note, or it is not that exact shape.
fn stamped_for(xml: &str) -> Option<&str> {
    let rest = xml[stamp_at(xml)..].strip_prefix(STAMP_OPEN)?.as_bytes();
    let window = &rest[..rest.len().min(STAMP_MAX + STAMP_CLOSE.len())];
    let end = window
        .windows(STAMP_CLOSE.len())
        .position(|w| w == STAMP_CLOSE.as_bytes())?;
    let stem = std::str::from_utf8(&rest[..end]).ok()?;
    (!stem.is_empty() && !stem.contains("--") && stem.len() <= STAMP_MAX).then_some(stem)
}

/// Read the cached checksum XML (raw), if any — parsed by `gog::checksum::parse`.
pub fn load_checksum(product_id: u64, dlc_id: Option<u64>, file_id: &str) -> Option<String> {
    let name = checksum_name(product_id, dlc_id, file_id);
    let xml = String::from_utf8(read(VERIFY, &name).ok()??).ok()?;
    // One saved by an earlier gogo has no note and is still used (its caller checks the
    // file name in it); one that says it was saved under another name is not.
    match stamped_for(&xml) {
        Some(stem) if name.strip_suffix(".xml") != Some(stem) => None,
        _ => Some(xml),
    }
}

/// Store the last checksum XML so `gogo verify` works offline (06 §3).
pub fn save_checksum(
    product_id: u64,
    dlc_id: Option<u64>,
    file_id: &str,
    xml: &str,
) -> anyhow::Result<()> {
    let name = checksum_name(product_id, dlc_id, file_id);
    let stem = name.strip_suffix(".xml").unwrap_or(&name);
    // The name goes into a comment: nothing in it may end the comment or be odd.
    anyhow::ensure!(
        stem.len() <= STAMP_MAX
            && stem
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
            && !stem.contains("--")
            && !stem.ends_with('-'),
        "{name:?} is not a name the checksum cache keeps"
    );
    write(VERIFY, &name, &stamped(xml, stem))
}

/// The cached document `xml` carries the note of [`save_checksum`] (one saved by an
/// earlier gogo does not).
pub fn is_stamped(xml: &str) -> bool {
    stamped_for(xml).is_some()
}

/// Replace the file `name` of the cache's `folder`, atomically
/// ([`PrivateDir::write_atomic`]), making the folders when they are missing.
fn write(folder: &str, name: &str, contents: &str) -> anyhow::Result<()> {
    super::folder::single_name(name)?;
    let path = cache_dir().join(folder);
    let Some(dir) = open_folder(&path, true)? else {
        anyhow::bail!("there is no cache folder to write {name} in");
    };
    dir.write_atomic(name, contents.as_bytes())
        .map_err(|e| anyhow::anyhow!("{} could not be written ({e})", path.join(name).display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_util::{Captured, private_tmp};
    use std::os::unix::fs::{PermissionsExt as _, symlink};

    fn product(id: u64) -> Product {
        serde_json::from_str(&format!(r#"{{"id":{id},"title":"T","game_type":"game"}}"#)).unwrap()
    }

    /// Runs `test` with `GOGO_HOME` at `home`.
    fn with_home(home: &Path, test: impl FnOnce()) {
        let _guard = crate::test_util::env_lock();
        let old = std::env::var_os("GOGO_HOME");
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", home) };
        test();
        // SAFETY: see above.
        unsafe {
            match old {
                Some(old) => std::env::set_var("GOGO_HOME", old),
                None => std::env::remove_var("GOGO_HOME"),
            }
        }
    }

    fn chmod(p: &Path, mode: u32) {
        std::fs::set_permissions(p, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    fn private_dir(p: &Path) {
        std::fs::create_dir(p).unwrap();
        chmod(p, 0o700);
    }

    #[test]
    fn product_round_trip() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            assert!(load_product(5).unwrap().is_none());
            assert!(product_age(5).is_none());
            assert!(!cache_dir().exists(), "a read makes nothing");
            save_product(&product(5)).unwrap();
            assert_eq!(load_product(5).unwrap().unwrap().id, 5);
            assert!(product_age(5).is_some());
            assert_eq!(
                product_path(5),
                dir.path().join("cache").join("products").join("5.json")
            );
        });
    }

    #[test]
    fn a_poorer_or_older_answer_replaces_nothing() {
        let full = serde_json::json!({"id": 5, "title": "T", "game_type": "game",
            "downloads": {"installers": [{"id": "a", "version": "1"}]},
            "expanded_dlcs": [{"id": 6}]});
        let parse = |v: &serde_json::Value| serde_json::from_value::<Product>(v.clone()).unwrap();
        let dir = private_tmp();
        with_home(dir.path(), || {
            let version = || {
                let p = load_product(5).unwrap().unwrap();
                p.downloads.unwrap().installers[0].version.clone().unwrap()
            };
            let soon = || SystemTime::now() + std::time::Duration::from_secs(60);
            assert!(refresh_product(&parse(&full), soon()).unwrap());
            let mut next = full.clone();
            next["downloads"]["installers"][0]["version"] = "2".into();
            for lacks in ["title", "game_type", "downloads", "expanded_dlcs"] {
                let mut poorer = next.clone();
                poorer.as_object_mut().unwrap().remove(lacks);
                assert!(
                    !refresh_product(&parse(&poorer), soon()).unwrap(),
                    "{lacks}"
                );
                assert_eq!(version(), "1");
            }
            // Written since GOG was asked.
            assert!(!refresh_product(&parse(&next), SystemTime::UNIX_EPOCH).unwrap());
            assert_eq!(version(), "1");
            assert!(refresh_product(&parse(&next), soon()).unwrap());
            assert_eq!(version(), "2");
        });
    }

    #[test]
    fn another_products_entry_is_a_miss() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            save_product(&product(5)).unwrap();
            save_product(&product(6)).unwrap();
            std::fs::rename(product_path(6), product_path(5)).unwrap();
            assert!(load_product(5).unwrap().is_none());
            assert!(load_typed_product(5).is_none());
        });
    }

    #[test]
    fn verify_cache_keys_dlc_and_base_apart() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            let base = checksum_path(7, None, "en1installer0");
            let dlc = checksum_path(7, Some(8), "en1installer0");
            assert_ne!(base, dlc, "A5: base and DLC files must not collide");
            assert!(base.to_string_lossy().contains("7-base-en1installer0.xml"));
            assert!(dlc.to_string_lossy().contains("7-8-en1installer0.xml"));

            assert_eq!(checksums().count(), 0);
            save_checksum(7, Some(8), "en1installer0", "<file/>").unwrap();
            assert_eq!(
                load_checksum(7, Some(8), "en1installer0").as_deref(),
                Some("<!--gogo-cache 7-8-en1installer0--><file/>")
            );
            assert_eq!(load_checksum(7, None, "en1installer0"), None);
            std::fs::write(dlc.with_file_name(".7-8-x.xml.1-0.tmp"), "").unwrap();
            let all: Vec<_> = checksums().collect();
            assert_eq!(
                all,
                [(
                    "7-8-en1installer0.xml".to_string(),
                    "<!--gogo-cache 7-8-en1installer0--><file/>".to_string()
                )]
            );
        });
    }

    const DOC: &str = r#"<file name="a.bin" available="1" md5="d41d8cd98f00b204e9800998ecf8427e" total_size="0" timestamp="1"/>"#;

    #[test]
    fn the_note_goes_after_an_xml_declaration_and_the_document_still_parses() {
        let decl = format!("<?xml version=\"1.0\" encoding=\"utf-8\"?>\n{DOC}");
        for xml in [DOC.to_string(), decl.clone(), format!("\u{feff}{decl}")] {
            let s = stamped(&xml, "7-base-f");
            assert_eq!(stamped_for(&s), Some("7-base-f"), "{s}");
            assert_eq!(
                crate::gog::checksum::parse(&s).unwrap().name,
                "a.bin",
                "{s}"
            );
        }
        let s = stamped(&decl, "7-base-f");
        assert!(s.starts_with("<?xml") && s.contains("?><!--gogo-cache 7-base-f-->"));
        assert_eq!(stamped_for(&decl), None);
    }

    #[test]
    fn a_file_id_that_could_end_the_note_is_not_cached() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            for bad in [
                "a-",
                "a--b",
                "a b",
                "a>b",
                "a\u{e9}",
                "../x",
                &"a".repeat(STAMP_MAX),
            ] {
                assert!(save_checksum(7, None, bad, DOC).is_err(), "{bad}");
            }
            assert_eq!(checksums().count(), 0);
            save_checksum(7, None, "en1installer0.x_y", DOC).unwrap();
            assert_eq!(checksums().count(), 1);
        });
    }

    #[test]
    fn a_note_after_a_bom_and_a_declaration_is_read_back_by_the_index() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            let xml = format!("\u{feff}<?xml version=\"1.0\"?>\n{DOC}");
            save_checksum(7, None, "a", &xml).unwrap();
            let all: Vec<_> = checksums().collect();
            assert_eq!(all.len(), 1);
            assert!(crate::gog::checksum::parse(&all[0].1).is_ok());
        });
    }

    #[test]
    fn a_malformed_note_is_none() {
        for bad in [
            "<!--gogo-cache -->x",
            "<!--gogo-cache a--b-->x",
            "<!--gogo-cache 7-base-f",
            " <!--gogo-cache 7-base-f-->x",
            "<!-- gogo-cache 7-base-f-->x",
        ] {
            assert_eq!(stamped_for(bad), None, "{bad}");
        }
        let long = format!("<!--gogo-cache {}-->", "a".repeat(STAMP_MAX + 1));
        assert_eq!(stamped_for(&long), None);
        // An unterminated note does not scan the rest of a big document.
        let open = format!("<!--gogo-cache {}", "a".repeat(10_000));
        assert_eq!(stamped_for(&open), None);
    }

    #[test]
    fn documents_swapped_between_names_or_saved_without_a_note_are_not_indexed() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            save_checksum(7, None, "one", DOC).unwrap();
            save_checksum(7, None, "two", DOC).unwrap();
            assert_eq!(checksums().count(), 2);
            let (one, two) = (checksum_path(7, None, "one"), checksum_path(7, None, "two"));
            let tmp = one.with_file_name("swap");
            std::fs::rename(&one, &tmp).unwrap();
            std::fs::rename(&two, &one).unwrap();
            std::fs::rename(&tmp, &two).unwrap();
            assert_eq!(checksums().count(), 0);
            assert_eq!(load_checksum(7, None, "one"), None);
            assert_eq!(load_checksum(7, None, "two"), None);
            // An entry from before the note: not indexed, still read by name.
            std::fs::write(&one, DOC).unwrap();
            assert_eq!(checksums().count(), 0);
            assert_eq!(load_checksum(7, None, "one").as_deref(), Some(DOC));
        });
    }

    #[test]
    fn a_file_id_with_a_path_in_it_is_not_a_cache_file() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            save_checksum(7, None, "x", "<file/>").unwrap();
            assert!(save_checksum(7, None, "../../../out", "<file/>").is_err());
            assert_eq!(load_checksum(7, None, "x/../x"), None);
            assert!(!dir.path().join("out.xml").exists());
        });
    }

    #[test]
    fn a_link_at_a_cache_subfolder_is_not_followed() {
        let dir = private_tmp();
        let outside = private_tmp();
        std::fs::write(outside.path().join("5.json"), r#"{"id":5,"title":"T"}"#).unwrap();
        std::fs::write(outside.path().join("7-base-a.xml"), "<theirs/>").unwrap();
        with_home(dir.path(), || {
            private_dir(&cache_dir());
            for name in [PRODUCTS, VERIFY] {
                symlink(outside.path(), cache_dir().join(name)).unwrap();
            }
            let log = Captured::default();
            log.during(|| {
                assert!(load_product(5).unwrap().is_none());
                assert!(load_product(5).unwrap().is_none());
                assert!(product_age(5).is_none());
                assert_eq!(load_checksum(7, None, "a"), None);
                assert_eq!(checksums().count(), 0);
            });
            // Once for each folder, however many reads.
            let text = log.text();
            assert_eq!(text.matches("the cache is not used").count(), 2, "{text}");
            let refused = save_product(&product(6)).unwrap_err();
            let e = refused.to_string();
            assert!(e.contains("will not follow"), "{e}");
            // The same refusal is reported once, whichever product it was.
            assert!(first_report(&refused));
            assert!(!first_report(&save_product(&product(8)).unwrap_err()));
            assert!(save_checksum(7, None, "b", "<file/>").is_err());
            assert_eq!(std::fs::read_dir(outside.path()).unwrap().count(), 2);
            // The control: without the links the same calls work.
            for name in [PRODUCTS, VERIFY] {
                std::fs::remove_file(cache_dir().join(name)).unwrap();
            }
            save_product(&product(6)).unwrap();
            assert!(load_product(6).unwrap().is_some());
        });
    }

    #[test]
    fn a_cache_reached_through_a_link_others_could_make_is_refused() {
        let area = private_tmp();
        let victim = area.path().join("victim");
        private_dir(&victim);
        let shared = area.path().join("shared");
        private_dir(&shared);
        symlink(&victim, shared.join("home")).unwrap();
        chmod(&shared, 0o777);
        with_home(&shared.join("home"), || {
            let e = save_product(&product(5)).unwrap_err().to_string();
            // `GOGO_HOME` is set: the XDG variable would move nothing.
            assert!(e.contains("point GOGO_HOME somewhere"), "{e}");
            assert!(!e.contains("XDG_CACHE_HOME"), "{e}");
            assert!(load_product(5).unwrap().is_none());
            assert_eq!(std::fs::read_dir(&victim).unwrap().count(), 0);
            // The control: where nobody else can make a name, the link is followed.
            chmod(&shared, 0o700);
            save_product(&product(5)).unwrap();
            assert!(victim.join("cache/products/5.json").is_file());
        });
    }

    fn mode_of(p: &Path) -> u32 {
        std::fs::metadata(p).unwrap().permissions().mode() & 0o7777
    }

    #[test]
    fn a_wide_cache_dir_is_closed_and_works() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            save_product(&product(5)).unwrap();
            chmod(&cache_dir(), 0o775);
            assert!(load_typed_product(5).is_some());
            assert_eq!(mode_of(&cache_dir()), 0o755);
            for name in [PRODUCTS, VERIFY] {
                std::fs::create_dir_all(cache_dir().join(name)).unwrap();
                chmod(&cache_dir().join(name), 0o777);
            }
            save_product(&product(6)).unwrap();
            save_checksum(6, None, "a", "<file/>").unwrap();
            for name in [PRODUCTS, VERIFY] {
                assert_eq!(mode_of(&cache_dir().join(name)), 0o755);
            }
            assert!(load_product(6).unwrap().is_some());
        });
    }

    #[test]
    fn the_state_dir_is_not_changed_for_the_covers_under_it() {
        let dir = private_tmp();
        let covers = dir.path().join("gui-cache");
        private_dir(&covers);
        chmod(&covers, 0o775);
        with_home(dir.path(), || {
            chmod(dir.path(), 0o775);
            let e = open_folder(&covers, true).err().unwrap().to_string();
            assert!(e.contains("can be changed"), "{e}");
            // It is the state dir, so its advice is the state dir's.
            assert!(e.contains("chmod 700"), "{e}");
            assert_eq!(mode_of(dir.path()), 0o775);
            assert_eq!(mode_of(&covers), 0o775);
            // Closed by hand, the covers' own folder is then closed by gogo.
            chmod(dir.path(), 0o755);
            assert!(open_folder(&covers, false).unwrap().is_some());
            assert_eq!(mode_of(&covers), 0o755);
        });
    }

    fn names_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<_> = std::fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_link_at_an_entry_is_not_read_and_a_write_replaces_it() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            save_product(&product(5)).unwrap();
            let victim = dir.path().join("victim");
            let theirs = r#"{"id":6,"title":"theirs"}"#;
            std::fs::write(&victim, theirs).unwrap();
            symlink(&victim, product_path(6)).unwrap();
            assert!(load_product(6).is_err());
            assert!(product_age(6).is_none());
            save_product(&product(6)).unwrap();
            assert!(!product_path(6).is_symlink());
            assert_eq!(std::fs::read_to_string(&victim).unwrap(), theirs);
        });
    }

    #[test]
    fn a_write_that_cannot_be_renamed_removes_its_temp_file() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            save_product(&product(5)).unwrap();
            // A folder is in the way of the entry.
            std::fs::create_dir(product_path(6)).unwrap();
            let e = save_product(&product(6)).unwrap_err().to_string();
            assert!(e.contains("6.json could not be written"), "{e}");
            assert_eq!(names_in(&cache_dir().join(PRODUCTS)), ["5.json", "6.json"]);
        });
    }

    #[test]
    fn two_threads_write_the_same_entry() {
        let dir = private_tmp();
        with_home(dir.path(), || {
            std::thread::scope(|s| {
                for _ in 0..2 {
                    s.spawn(|| {
                        for _ in 0..50 {
                            save_product(&product(5)).unwrap();
                        }
                    });
                }
            });
            assert_eq!(load_product(5).unwrap().unwrap().id, 5);
            assert_eq!(names_in(&cache_dir().join(PRODUCTS)), ["5.json"]);
        });
    }
}
