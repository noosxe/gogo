//! `PlainField` is the binder's proof that a clipboard argument was a plain field path
//! (design 26 §4.1). Nothing else in the workspace's shipped sources may make one.

use std::fs;
use std::path::{Path, PathBuf};

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

#[test]
fn only_the_binder_makes_a_plain_field_mark() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut callers = Vec::new();
    for entry in fs::read_dir(&crates).expect("the crates folder").flatten() {
        let mut files = Vec::new();
        rust_files(&entry.path().join("src"), &mut files);
        for file in files {
            let text = fs::read_to_string(&file).expect("a source file");
            if text.contains("from_binder") {
                callers.push(file.strip_prefix(&crates).unwrap().to_path_buf());
            }
        }
    }
    callers.sort();
    let allowed = [
        "gogo-contract/src/actions.rs",
        "gogo-skin/src/bind/actions.rs",
    ];
    let callers: Vec<_> = callers
        .iter()
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect();
    assert_eq!(callers, allowed, "who calls `from_binder`");
}
