use std::path::PathBuf;

use gogo::state::State;
use gogo::state::records::InstallRecord;
use gogo_contract::Value;

use super::*;
use crate::core::actions::tests::Driven;
use crate::core::local_tests::{ID, build_game, isolated_in, root, tree};
use crate::core::tests::OPENED;

fn isolated(test: &str) -> bool {
    isolated_in("core::folders::tests", test, false)
}

fn make(dir: &Path) {
    std::fs::create_dir_all(dir).expect("a folder");
}

fn record(dlc_id: Option<u64>, path: &str) -> InstallRecord {
    InstallRecord {
        product_id: 10,
        dlc_id,
        product_title: None,
        file_id: path.to_string(),
        entry_id: "en1installer0".to_string(),
        kind: "installer".to_string(),
        version: None,
        build_id: None,
        checksum_ts: None,
        size: 1,
        path: PathBuf::from(path),
        installed_at: "2001-02-03T04:05:06Z".to_string(),
    }
}

#[test]
fn each_folder_is_found_only_once_it_is_there() {
    if !isolated("each_folder_is_found_only_once_it_is_there") {
        return;
    }
    let downloads = root().join("downloads");
    let find = |which| find(10, which, &downloads);
    let all = [Which::Game, Which::Prefix, Which::Logs, Which::Saves];
    for which in all {
        assert_eq!(find(which), None, "{which:?}");
    }

    // Downloads only: the base game's folder before a DLC's.
    let mut state = State::default();
    state.installs.push(record(Some(11), "made_up/dlc/add.exe"));
    state.installs.push(record(None, "made_up/setup.exe"));
    state.save().expect("a state file");
    make(&downloads.join("made_up/dlc"));
    assert_eq!(find(Which::Game), Some(downloads.join("made_up")));

    // Built: the game's files.
    build_game();
    assert_eq!(find(Which::Game), Some(root().join("games/10/game")));
    assert_eq!(find(Which::Prefix), None);
    assert_eq!(find(Which::Saves), None);

    make(&root().join("games/10/prefix"));
    let logs = gogo::state::logs_root().join(ID);
    make(&logs);
    let before = tree(&root());
    assert_eq!(find(Which::Prefix), Some(root().join("games/10/prefix")));
    assert_eq!(find(Which::Logs), Some(logs));
    assert_eq!(find(Which::Saves), None, "no configuration cached");
    assert_eq!(tree(&root()), before, "nothing is made or written");
}

#[test]
fn a_press_opens_the_folder_or_says_there_is_none() {
    if !isolated("a_press_opens_the_folder_or_says_there_is_none") {
        return;
    }
    build_game();
    tokio::runtime::Runtime::new()
        .expect("a runtime")
        .block_on(async {
            let mut d = Driven::new().await;
            d.invoke("game.open_folder", &[("which", Value::str("prefix"))]);
            let said = d.error().await;
            assert_eq!(
                said,
                "There is no folder to open: This game has no prefix on this machine."
            );
            assert!(OPENED.lock().expect("opened").is_empty());

            d.invoke("game.open_folder", &[("which", Value::str("game"))]);
            d.until("the folder", |_| !OPENED.lock().expect("opened").is_empty())
                .await;
            assert_eq!(
                *OPENED.lock().expect("opened"),
                [root().join("games/10/game")]
            );
            assert!(d.model.modal().is_none());
        });
}
