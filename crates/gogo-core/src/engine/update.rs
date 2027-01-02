//! `gogo update` (#1222): which downloaded installers have a newer version.

use std::io::ErrorKind;
use std::path::Path;
use std::sync::Arc;

use super::{JobScope, Summary, download_root, execute_job, plan};
use crate::app::AppContext;
use crate::engine::select::Filters;
use crate::engine::task::{FileTask, Status};
use crate::fmt::visible;
use crate::gog::catalog::Product;
use crate::state::records::is_outdated;
use crate::state::{State, cache};

/// What [`plan_update`] found.
#[derive(Debug, Default)]
pub struct UpdatePlan {
    /// The files of the downloaded installers: [`Status::Present`] ones are up to date.
    pub tasks: Vec<FileTask>,
    /// Said for the games with a newer installer that is left out.
    pub skipped: Vec<String>,
}

/// Whether an installer of `product_id` itself was downloaded.
pub fn has_installer(ctx: &AppContext, product_id: u64) -> bool {
    let state = ctx.state.lock().expect("state lock");
    let mut installs = state.installs.iter();
    installs.any(|r| r.product_id == product_id && r.dlc_id.is_none() && r.kind == "installer")
}

/// Why an update of every game can't start: without the download folder's disk, all
/// installers look gone.
pub fn downloads_missing(state: &State, root: &Path) -> Option<String> {
    if state.installs.is_empty() {
        return None;
    }
    let folder = format!(
        "the download folder {}",
        visible(&root.display().to_string())
    );
    match std::fs::read_dir(root).map(|mut dir| dir.next().is_none()) {
        Ok(false) => None,
        Err(e) if e.kind() != ErrorKind::NotFound => Some(format!(
            "{folder} can't be read, so nothing was updated: {e}"
        )),
        _ => Some(format!(
            "{folder} is missing or empty, so nothing was updated. If it is on a disk that \
             isn't connected, connect it. Otherwise gogo update <id> downloads a newer installer \
             there"
        )),
    }
}

/// The installers that were downloaded, on any system and in any language, each with all
/// of its files: a new version can have more parts (#1273). With `all`, an installer
/// with no file left in the download folder is left out.
pub async fn plan_update(ctx: &Arc<AppContext>, products: &[Product], all: bool) -> UpdatePlan {
    let root = download_root(ctx);
    let mut tasks = plan(ctx, products, &Filters::default(), false).await;
    let records = ctx.state.lock().expect("state lock").installs.clone();
    // The games with something left out, and whether that is known.
    // Where a `gogo download --dir` put a file isn't recorded, so none is called deleted.
    let mut left_out: Vec<(u64, String, bool)> = Vec::new();
    tasks.retain(|t| {
        let record = |id: &str| {
            records
                .iter()
                .find(|r| r.product_id == t.product_id && r.dlc_id == t.dlc_id && r.file_id == id)
        };
        let files = &t.entry.files;
        let have: Vec<_> = files.iter().filter_map(|f| record(&f.id)).collect();
        if have.is_empty() {
            return false;
        }
        let version = t.entry.version.as_deref();
        let newer = have.iter().any(|r| is_outdated(r, version, None, false));
        if !newer && have.len() == files.len() {
            return t.status == Status::Present;
        }
        if !all {
            return true;
        }
        let there: Vec<_> = have.iter().map(|r| exists(&root.join(&r.path))).collect();
        if there.contains(&Some(true)) {
            return true;
        }
        if newer {
            let gone = !there.contains(&None);
            match left_out.iter_mut().find(|(id, ..)| *id == t.product_id) {
                Some(game) => game.2 &= gone,
                None => {
                    let title = t.product_title.clone();
                    let title = title.unwrap_or_else(|| t.product_id.to_string());
                    left_out.push((t.product_id, title, gone));
                }
            }
        }
        false
    });
    let say = |(id, title, gone): (u64, String, bool)| {
        let what = match (gone, tasks.iter().any(|t| t.product_id == id)) {
            (true, false) => "skipped, its installer isn't in the download folder",
            (true, true) => "skipped an installer that isn't in the download folder",
            (false, _) => {
                "skipped, gogo can't tell whether its installer is still there (is its disk \
                 connected?)"
            }
        };
        let title = visible(&title);
        format!("{title}: {what}. gogo update {id} downloads the newer one there")
    };
    let skipped = left_out.into_iter().map(say).collect();
    UpdatePlan { tasks, skipped }
}

/// Keep `product`, which GOG was `asked` for at that time, for the commands that only look
/// at the cache. What to warn of, unless this process has said it.
pub fn keep_entry(product: &Product, asked: std::time::SystemTime) -> Option<String> {
    let e = cache::refresh_product(product, asked).err()?;
    cache::first_report(&e).then(|| format!("catalog cache write failed: {e}"))
}

/// Whether the file at `path` is there; `None` when that can't be told.
fn exists(path: &Path) -> Option<bool> {
    match std::fs::metadata(path) {
        Ok(_) => Some(true),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            // A link to nowhere on the way can lead to a disk that isn't connected.
            let last = path.ancestors().find(|p| p.symlink_metadata().is_ok())?;
            last.metadata().ok().map(|_| false)
        }
        Err(_) => None,
    }
}

/// [`super::execute`] for the files of an [`UpdatePlan`].
pub async fn execute(ctx: &Arc<AppContext>, tasks: Vec<FileTask>) -> Summary {
    execute_job(ctx, &JobScope::command(ctx).updating(), tasks).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::append_record;
    use crate::engine::tests::{TestEnv, test_ctx};
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::method};

    const WINDOWS: [&str; 2] = ["en1installer0", "en1installer1"];
    const MAC: &str = "en2installer0";
    const GERMAN: &str = "de1installer0";

    /// A game with a Windows installer of two parts, a Mac and a German Windows one, all
    /// at 2.0, as a fake server serves it.
    struct Game {
        dir: tempfile::TempDir,
        ctx: Arc<AppContext>,
        product: Product,
    }

    impl Game {
        /// The files in `have` were downloaded at the version beside them.
        async fn new(have: &[(&str, &str)]) -> Game {
            let dir = tempfile::tempdir().unwrap();
            let ctx = test_ctx(dir.path()).await;
            let entry = |ids: &[&str], os: &str, language: &str| {
                let file = |id| serde_json::json!({"id": id, "size": 5, "downlink": "x"});
                let files: Vec<_> = ids.iter().map(file).collect();
                serde_json::json!({"id": format!("installer_{os}_{language}"), "os": os,
                    "language": language, "version": "2.0", "total_size": 5, "files": files})
            };
            let body = serde_json::json!({"id": 7, "title": "Game\n", "downloads": {
                "installers": [entry(&WINDOWS, "windows", "en"), entry(&[MAC], "mac", "en"),
                    entry(&[GERMAN], "windows", "de")]}});
            let server = MockServer::start().await;
            Mock::given(method("GET"))
                .respond_with(ResponseTemplate::new(200).set_body_json(body))
                .mount(&server)
                .await;
            std::fs::create_dir(dir.path().join("Game")).unwrap();
            std::fs::write(dir.path().join("other"), "").unwrap();
            for (n, (id, version)) in have.iter().enumerate() {
                let path = format!("Game/{id}");
                std::fs::write(dir.path().join(&path), "12345").unwrap();
                let record = serde_json::json!({"product_id": 7, "file_id": id, "entry_id": "x",
                    "kind": "installer", "version": version, "size": 5, "path": path,
                    "installed_at": format!("2026-01-0{}T00:00:00Z", n + 1)});
                let record = serde_json::from_value(record).unwrap();
                ctx.state.lock().unwrap().installs.push(record);
            }
            let product = crate::gog::catalog::detail_at(&ctx.http, "t", 7, &server.uri())
                .await
                .unwrap();
            Game { dir, ctx, product }
        }

        fn delete(&self, ids: &[&str]) {
            for id in ids {
                std::fs::remove_file(self.dir.path().join("Game").join(id)).unwrap();
            }
        }

        /// What an update fetches, and what it says it leaves out.
        async fn due(&self, all: bool) -> (Vec<String>, Vec<String>) {
            let plan = plan_update(&self.ctx, std::slice::from_ref(&self.product), all).await;
            let due = plan.tasks.iter().filter(|t| t.status != Status::Present);
            (due.map(|t| t.file.id.clone()).collect(), plan.skipped)
        }
    }

    async fn updated(have: &[(&str, &str)]) -> Vec<String> {
        let game = Game::new(have).await;
        let (ids, skipped) = game.due(true).await;
        assert_eq!(game.due(false).await, (ids.clone(), vec![]));
        assert!(skipped.is_empty(), "{skipped:?}");
        ids
    }

    /// On every host the same, whatever the config names.
    #[tokio::test]
    async fn an_update_follows_what_was_downloaded() {
        let (mac, german) = ((MAC, "1.0"), (GERMAN, "1.0"));
        assert_eq!(updated(&[mac]).await, [MAC]);
        assert_eq!(updated(&[german]).await, [GERMAN]);
        assert_eq!(updated(&[mac, german]).await, [MAC, GERMAN]);
        // What is at the newest version stays, beside one that isn't.
        assert_eq!(updated(&[(MAC, "2.0"), german]).await, [GERMAN]);
        assert_eq!(updated(&[]).await, [""; 0]);
        assert!(has_installer(&Game::new(&[mac]).await.ctx, 7));
        assert!(!has_installer(&Game::new(&[]).await.ctx, 7));
    }

    /// #1273: the new version's second part comes along.
    #[tokio::test]
    async fn an_update_takes_the_parts_a_new_version_added() {
        assert_eq!(updated(&[(WINDOWS[0], "1.0")]).await, WINDOWS);
        assert_eq!(updated(&WINDOWS.map(|id| (id, "1.0"))).await, WINDOWS);
        // A first download that stopped after one part.
        assert_eq!(updated(&[(WINDOWS[0], "2.0")]).await, WINDOWS[1..]);
        assert_eq!(updated(&WINDOWS.map(|id| (id, "2.0"))).await, [""; 0]);
    }

    #[tokio::test]
    async fn all_leaves_out_what_isnt_in_the_download_folder() {
        let again = "gogo update 7 downloads the newer one there";
        let game = Game::new(&WINDOWS.map(|id| (id, "1.0"))).await;
        // One part is left: the installer is still there.
        game.delete(&WINDOWS[..1]);
        assert_eq!(game.due(true).await.0, WINDOWS);
        game.delete(&WINDOWS[1..]);
        let said =
            format!("Game\\u{{a}}: skipped, its installer isn't in the download folder. {again}");
        assert_eq!(game.due(true).await, (vec![], vec![said]));
        assert_eq!(game.due(false).await.0, WINDOWS);

        let game = Game::new(&[(GERMAN, "1.0"), (MAC, "1.0")]).await;
        game.delete(&[GERMAN]);
        let said = format!(
            "Game\\u{{a}}: skipped an installer that isn't in the download folder. {again}"
        );
        assert_eq!(game.due(true).await, (vec![MAC.into()], vec![said]));
        assert_eq!(game.due(false).await.0, [MAC, GERMAN]);

        // Nothing newer: nothing is said.
        let game = Game::new(&[(GERMAN, "2.0")]).await;
        game.delete(&[GERMAN]);
        assert_eq!(game.due(true).await, (vec![], vec![]));
    }

    /// The record of a `gogo download --dir` names no folder: the file looks gone.
    #[tokio::test]
    async fn an_installer_in_another_folder_isnt_called_deleted() {
        let _home = TestEnv::new();
        let other = tempfile::tempdir().unwrap();
        let dest = other.path().join("Game/setup.exe");
        std::fs::create_dir(dest.parent().unwrap()).unwrap();
        std::fs::write(&dest, "12345").unwrap();
        let game = Game::new(&[]).await;
        let products = std::slice::from_ref(&game.product);
        let mut tasks = plan(&game.ctx, products, &Filters::default(), false).await;
        tasks.retain(|t| t.file.id == GERMAN);
        tasks[0].entry.version = Some("1.0".into());
        let xml = crate::engine::tests::checksum_xml("setup.exe", &[("a", 0, 4)]);
        let doc = crate::gog::checksum::parse(&xml).unwrap();
        let there = test_ctx(other.path()).await;
        assert!(append_record(&there, &tasks[0], &doc, &dest, false));
        let installs = there.state.lock().unwrap().installs.clone();
        game.ctx.state.lock().unwrap().installs = installs;

        let (ids, said) = game.due(true).await;
        assert!(ids.is_empty() && said.len() == 1, "{ids:?} {said:?}");
        assert!(said[0].contains("isn't in the download folder"), "{said:?}");
        assert!(dest.is_file());
        assert_eq!(game.due(false).await.0, [GERMAN]);
    }

    #[tokio::test]
    async fn what_cant_be_looked_at_is_said() {
        let game = Game::new(&[(GERMAN, "1.0")]).await;
        let root = game.dir.path();
        let state = game.ctx.state.lock().unwrap().clone();
        assert_eq!(downloads_missing(&state, root), None);
        // The game's folder is on a disk that isn't connected.
        std::fs::remove_dir_all(root.join("Game")).unwrap();
        std::os::unix::fs::symlink(root.join("no-disk/Game"), root.join("Game")).unwrap();
        let (ids, said) = game.due(true).await;
        assert!(ids.is_empty() && said.len() == 1, "{ids:?} {said:?}");
        assert!(said[0].contains("can't tell"), "{said:?}");
        // So is the whole download folder: gone, or an empty place for the disk.
        std::fs::remove_file(root.join("Game")).unwrap();
        std::fs::remove_file(root.join("other")).unwrap();
        let said = downloads_missing(&state, root).unwrap();
        assert!(said.contains("is missing or empty"), "{said}");
        std::fs::remove_dir(root).unwrap();
        assert_eq!(downloads_missing(&state, root).unwrap(), said);
    }

    #[test]
    fn a_catalog_entry_that_cant_be_kept_is_a_warning() {
        let _guard = crate::test_util::env_lock();
        let dir = crate::test_util::private_tmp();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", dir.path()) };
        let product = serde_json::from_value(serde_json::json!({"id": 7, "title": "G"}));
        let (product, now) = (product.unwrap(), std::time::SystemTime::now());
        let kept = keep_entry(&product, now);
        let there = cache::load_product(7).unwrap().is_some();
        std::fs::remove_dir_all(dir.path().join("cache")).unwrap();
        std::fs::write(dir.path().join("cache"), "in the way").unwrap();
        let failed = keep_entry(&product, now);
        let again = keep_entry(&product, now);
        // SAFETY: as above.
        unsafe { std::env::remove_var("GOGO_HOME") };
        assert_eq!((kept, there), (None, true));
        let failed = failed.unwrap();
        assert!(
            failed.starts_with("catalog cache write failed: "),
            "{failed}"
        );
        assert_eq!(again, None, "said once");
    }
}
