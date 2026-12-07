//! Built-in skins as data, embedded with `include_bytes!` and loaded through the same public
//! loader as any other skin (design 24 §2, design 26 S17, design 27 §10).
//!
//! A [`BuiltinSkin`] is a name and a static list of `(relative path, bytes)`: the shape
//! `SkinPackage::from_files` takes. This crate depends on no other crate of the workspace.
#![deny(unsafe_code)]

/// One built-in skin: the files of its folder, with paths relative to it and `/` separators.
#[derive(Debug, Clone, Copy)]
pub struct BuiltinSkin {
    /// The skin's name, also the name in its `skin.kdl`.
    pub name: &'static str,
    /// Every file of the skin, `skin.kdl` included.
    pub files: &'static [(&'static str, &'static [u8])],
}

impl BuiltinSkin {
    /// The files as owned data, ready for `SkinPackage::from_files(name, files)`.
    pub fn to_files(&self) -> Vec<(String, Vec<u8>)> {
        self.files
            .iter()
            .map(|(p, d)| ((*p).to_owned(), d.to_vec()))
            .collect()
    }
}

/// The files of one skin folder under `skins/`.
macro_rules! files {
    ($skin:literal: $($rel:literal),+ $(,)?) => {
        &[$((
            $rel,
            include_bytes!(concat!("../skins/", $skin, "/", $rel)) as &[u8],
        )),+]
    };
}

/// The Default skin (design 26 §8): the fallback for every route.
pub const DEFAULT: BuiltinSkin = BuiltinSkin {
    name: "default",
    files: files!("default":
        "skin.kdl",
        "tokens.kdl",
        "styles.kdl",
        "components/stock.kdl",
        "components/game.kdl",
        "components/library.kdl",
        "components/queue.kdl",
        "components/saves.kdl",
        "components/apps.kdl",
        "components/runtimes.kdl",
        "components/doctor.kdl",
        "components/shell.kdl",
        "routes/shell.kdl",
        "routes/game.kdl",
        "routes/sign-in.kdl",
        "routes/library.kdl",
        "routes/queue.kdl",
        "routes/updates.kdl",
        "routes/saves.kdl",
        "routes/apps.kdl",
        "routes/runtimes.kdl",
        "routes/doctor.kdl",
        "routes/settings.kdl",
        "routes/about.kdl",
    ),
};

/// Instrument: a light chassis with modules, keys, lamps and backlit displays.
pub const INSTRUMENT: BuiltinSkin = BuiltinSkin {
    name: "instrument",
    files: files!("instrument":
        "skin.kdl",
        "tokens.kdl",
        "styles.kdl",
        "components/stock.kdl",
        "components/game.kdl",
        "components/library.kdl",
        "components/queue.kdl",
        "components/saves.kdl",
        "components/apps.kdl",
        "components/runtimes.kdl",
        "components/doctor.kdl",
        "components/shell.kdl",
        "routes/shell.kdl",
        "routes/game.kdl",
        "routes/sign-in.kdl",
        "routes/library.kdl",
        "routes/queue.kdl",
        "routes/updates.kdl",
        "routes/saves.kdl",
        "routes/apps.kdl",
        "routes/runtimes.kdl",
        "routes/doctor.kdl",
        "routes/settings.kdl",
        "routes/about.kdl",
    ),
};

/// Slab: flat blocks, thick ink outlines and hard shadows, in a light set.
pub const SLAB: BuiltinSkin = BuiltinSkin {
    name: "slab",
    files: files!("slab":
        "skin.kdl",
        "tokens.kdl",
        "styles.kdl",
        "components/stock.kdl",
        "components/game.kdl",
        "components/library.kdl",
        "components/queue.kdl",
        "components/saves.kdl",
        "components/apps.kdl",
        "components/runtimes.kdl",
        "components/doctor.kdl",
        "components/shell.kdl",
        "routes/shell.kdl",
        "routes/game.kdl",
        "routes/sign-in.kdl",
        "routes/library.kdl",
        "routes/queue.kdl",
        "routes/updates.kdl",
        "routes/saves.kdl",
        "routes/apps.kdl",
        "routes/runtimes.kdl",
        "routes/doctor.kdl",
        "routes/settings.kdl",
        "routes/about.kdl",
    ),
};

/// The Default skin.
pub fn default() -> BuiltinSkin {
    DEFAULT
}

/// Every built-in skin, in the order they are offered: Default first.
pub fn builtin() -> &'static [BuiltinSkin] {
    &[DEFAULT, INSTRUMENT, SLAB]
}

/// The built-in skin called `name`.
pub fn named(name: &str) -> Option<BuiltinSkin> {
    builtin().iter().find(|skin| skin.name == name).copied()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;
    use std::path::Path;

    fn walk(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
        for e in std::fs::read_dir(dir).expect("read dir").flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, out);
            } else {
                let rel = p.strip_prefix(root).expect("under root");
                out.insert(rel.to_str().expect("utf-8").replace('\\', "/"));
            }
        }
    }

    #[test]
    fn every_file_under_a_skin_folder_is_listed_and_nothing_else() {
        let skins = Path::new(env!("CARGO_MANIFEST_DIR")).join("skins");
        let mut folders = BTreeSet::new();
        for e in std::fs::read_dir(&skins).expect("skins").flatten() {
            folders.insert(e.file_name().to_str().expect("utf-8").to_owned());
        }
        let listed: BTreeSet<String> = builtin().iter().map(|s| s.name.to_owned()).collect();
        assert_eq!(folders, listed, "a skin folder and the list disagree");
        for skin in builtin() {
            let root = skins.join(skin.name);
            let mut on_disk = BTreeSet::new();
            walk(&root, &root, &mut on_disk);
            let in_list: BTreeSet<String> =
                skin.files.iter().map(|(p, _)| (*p).to_owned()).collect();
            assert_eq!(
                skin.files.len(),
                in_list.len(),
                "{}: a path twice",
                skin.name
            );
            assert_eq!(on_disk, in_list, "{}", skin.name);
            for (p, data) in skin.files {
                assert_eq!(&std::fs::read(root.join(p)).expect("read"), data, "{p}");
            }
        }
    }
}
