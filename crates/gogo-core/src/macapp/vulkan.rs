//! Vulkan on the CrossOver 26 engine (#1194, design 16 §3.1).
//!
//! The engine's `winevulkan.so` loads a Vulkan loader, not MoltenVK, and the
//! loader finds no driver: `Frameworks/` has `libMVK.dylib` but no JSON file
//! that names it. gogo writes that file ([`write_driver`]) and the launcher
//! points `VK_DRIVER_FILES` at it, for games that use Vulkan only
//! ([`decide`]): with a driver, Wine records the video memory in the prefix's
//! registry from Vulkan, and its 32-bit value (`MemorySize`, WMI's
//! `AdapterRAM`) comes out as 0 where a Direct3D game reads 1 GB today.

use std::io::{self, Write as _};
use std::path::{Path, PathBuf};

use super::compat::Sourced;
use super::pe;
use super::runtime::Runtime;

/// Store engines that get the driver file. Named one by one, because it
/// changes how an engine behaves: an engine whose wined3d tries Vulkan first
/// for Direct3D 10/11 (CrossOver's own order, so expected of `winecx`,
/// CrossOver 24) would leave OpenGL as soon as a driver shows up. `winecx26`
/// carries a patch that puts OpenGL first, and Direct3D 9 and 11 were seen to
/// stay on it with the driver on. Check that before adding an engine.
const ENGINES: &[&str] = &["winecx26"];

/// The driver file, beside the library it names. The launcher has the name too.
pub const DRIVER_FILE: &str = "MoltenVK_icd.json";
/// MoltenVK in the engine's `Frameworks/`.
const LIBRARY: &str = "libMVK.dylib";

/// A relative `library_path` is relative to the file itself, so it holds in
/// the store and inside a portable bundle. `is_portability_driver` is false on
/// purpose: the loader hides a portability driver from a program that doesn't
/// ask for one, and Wine doesn't.
const DRIVER_JSON: &str = r#"{
    "file_format_version": "1.0.1",
    "ICD": {
        "library_path": "./libMVK.dylib",
        "api_version": "1.4.0",
        "is_portability_driver": false
    }
}
"#;

/// Does the store engine `id` get the driver file?
pub fn engine_has_driver(id: &str) -> bool {
    ENGINES.contains(&id)
}

/// The store id of `rt`'s engine; `None` outside the store.
fn engine_id(rt: &Runtime) -> Option<String> {
    let r = super::launch::runtime_ref(rt);
    (!r.starts_with("path:"))
        .then(|| r.split_once('/').map(|(id, _)| id.to_string()))
        .flatten()
}

/// Is the driver on for a game, and what set-up says about it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Decision {
    pub on: bool,
    pub note: Option<String>,
    pub warning: Option<String>,
}

/// The driver for a game on `rt`: the `vulkan` switch of the compat files,
/// else on when the scan of the game folder `tree` classes the game as Vulkan,
/// a program in it imports `vulkan-1.dll`, or a DLL does and the game isn't
/// classed as Direct3D (such games ship Vulkan libraries they don't draw
/// with). The name found as text only doesn't count (engines carry it for a
/// renderer the game may never use), and neither does a copy of the loader. The user's
/// own `VK_*` variables win over all of this, in the launcher.
pub fn decide(
    rt: &Runtime,
    switch: Option<&Sourced<bool>>,
    tree: Option<&Path>,
    exe: Option<&Path>,
) -> Decision {
    let off = Decision::default();
    if !engine_id(rt).is_some_and(|id| engine_has_driver(&id)) {
        return Decision {
            warning: switch.is_some_and(|s| s.value).then(|| {
                format!(
                    "`vulkan = true` has no effect on this runtime: gogo sets up a Vulkan \
                     driver on {} only",
                    ENGINES.join(", ")
                )
            }),
            ..off
        };
    }
    let (on, why) = match (switch, tree) {
        (Some(s), _) => (
            s.value,
            format!("`vulkan = {}` ({})", s.value, s.layer.describe()),
        ),
        (None, Some(tree)) => from_tree(tree, exe),
        (None, None) => (false, "no game folder to scan".to_string()),
    };
    let state = if on { "on" } else { "off" };
    Decision {
        on,
        note: Some(format!("Vulkan driver {state}: {why}")),
        ..off
    }
}

/// For the games the scan may have missed.
const TURN_ON: &str = "if the game uses Vulkan, `vulkan = true` under [platforms.macos] in its \
                       override file turns it on";

fn from_tree(tree: &Path, exe: Option<&Path>) -> (bool, String) {
    let scan = match exe {
        Some(exe) => pe::scan_exe(tree, exe),
        None => pe::scan(tree),
    };
    let found = pe::importers_of(tree, exe, pe::VULKAN_LOADER);
    if let Some(file) = found.program {
        return (true, format!("{file} imports {}", pe::VULKAN_LOADER));
    }
    let graphics = scan.as_ref().map(|s| s.graphics).ok();
    if graphics == Some(pe::GraphicsApi::Vulkan) {
        return (true, "the import scan classes the game as Vulkan".into());
    }
    if let Some(file) = found.library {
        // An upscaler's Vulkan variant, say: not how a Direct3D game draws.
        use pe::GraphicsApi as A;
        return if matches!(graphics, Some(A::D3dLegacy | A::D3d11 | A::D3d12)) {
            (
                false,
                format!(
                    "this is a Direct3D game, and only a library in it, {file}, imports {}; {TURN_ON}",
                    pe::VULKAN_LOADER
                ),
            )
        } else {
            (true, format!("{file} imports {}", pe::VULKAN_LOADER))
        };
    }
    let Ok(scan) = scan else {
        return (
            false,
            format!("nothing in the game folder imports {}", pe::VULKAN_LOADER),
        );
    };
    let named = scan
        .files
        .iter()
        .filter(|f| !f.path.to_ascii_lowercase().ends_with(pe::VULKAN_LOADER))
        .find(|f| f.runtime_loaded.contains(pe::VULKAN_LOADER));
    (
        false,
        match named {
            Some(f) => format!("{} only names {}; {TURN_ON}", f.path, pe::VULKAN_LOADER),
            None => format!("nothing in the game folder imports {}", pe::VULKAN_LOADER),
        },
    )
}

/// Does the launcher inside `bundle` know the driver file? It is sealed at
/// build, so one from before #1194 doesn't. True when it can't be read.
pub fn launcher_knows(bundle: &Path) -> bool {
    super::bundle::executable(bundle)
        .and_then(|p| std::fs::read_to_string(p).ok())
        .is_none_or(|script| script.contains(DRIVER_FILE))
}

/// [`decide`], then the driver file in `rt`'s store entry when it's on. A
/// file that can't be written turns the driver off with a warning: the game
/// runs as it did without one.
pub fn prepare(
    rt: &Runtime,
    switch: Option<&Sourced<bool>>,
    tree: Option<&Path>,
    exe: Option<&Path>,
) -> Decision {
    let mut d = decide(rt, switch, tree, exe);
    if d.on
        && let Err(e) = store_frameworks(rt)
            .ok_or_else(|| io::Error::other("the runtime has no Frameworks dir"))
            .and_then(|dir| write_driver(&dir))
    {
        d.on = false;
        d.note = None;
        d.warning = Some(format!(
            "no Vulkan driver for this game: could not write {DRIVER_FILE} into the runtime ({e})"
        ));
    }
    d
}

/// `Frameworks/` of the base entry `rt` belongs to: a derived runtime's is a
/// link to it, which nothing is written through.
fn store_frameworks(rt: &Runtime) -> Option<PathBuf> {
    let r = super::launch::runtime_ref(rt);
    let (id, ver) = r.split_once('/')?;
    let base = ver.split_once('+').map_or(ver, |(b, _)| b);
    Some(
        super::store::runtimes_dir()
            .join(id)
            .join(base)
            .join("Frameworks"),
    )
}

/// Put the driver file into `frameworks`, beside `libMVK.dylib`. Nothing is
/// written when it's right already. Otherwise a temporary file of a name of
/// its own is renamed over it: two set-ups at once each leave a whole file,
/// and a link in its place is replaced, never followed.
pub fn write_driver(frameworks: &Path) -> io::Result<()> {
    if !frameworks.symlink_metadata()?.is_dir() {
        return Err(io::Error::other("Frameworks is not a directory"));
    }
    if !frameworks.join(LIBRARY).is_file() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("the runtime has no {LIBRARY}"),
        ));
    }
    let path = frameworks.join(DRIVER_FILE);
    if path.symlink_metadata().is_ok_and(|m| m.is_file())
        && std::fs::read(&path).is_ok_and(|b| b == DRIVER_JSON.as_bytes())
    {
        return Ok(());
    }
    let (tmp, mut file) = temp_beside(&path)?;
    let written = file
        .write_all(DRIVER_JSON.as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| std::fs::rename(&tmp, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    written
}

/// A new file in `path`'s dir. `create_new` never opens what is there already,
/// a link included, so no two callers share one.
fn temp_beside(path: &Path) -> io::Result<(PathBuf, std::fs::File)> {
    let mut n = 0;
    loop {
        let tmp = path.with_file_name(format!(".{DRIVER_FILE}.{}-{n}", std::process::id()));
        match std::fs::File::create_new(&tmp) {
            Ok(file) => return Ok((tmp, file)),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && n < 100 => n += 1,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::compat::Layer;
    use super::super::pe::tests::{Pe, put};
    use super::super::runtime::RuntimeMode;
    use super::*;

    /// A store runtime `r` (`<id>/<ver>`) under a data root of the test's own.
    fn with_store(test: impl FnOnce(&Path, &dyn Fn(&str) -> Runtime)) {
        let _g = crate::test_util::env_lock();
        let tmp = tempfile::tempdir().unwrap();
        // SAFETY: env mutation under the shared env mutex.
        unsafe { std::env::set_var("GOGO_HOME", tmp.path().join("home")) };
        test(tmp.path(), &|r| {
            let root = super::super::store::runtimes_dir().join(r);
            Runtime {
                mode: RuntimeMode::Auto,
                kind: "test",
                wine: root.join("engine/bin/wine"),
                root,
                version: "wine-11.0".into(),
                min_macos: None,
            }
        });
        unsafe { std::env::remove_var("GOGO_HOME") };
    }

    fn imports<'a>(imports: &'a [&'a str]) -> Pe<'a> {
        Pe {
            pe64: true,
            imports,
            ..Pe::default()
        }
    }

    #[test]
    fn the_game_folder_decides() {
        const TEXT: &[u8] = b"\0vulkan-1.dll\0";
        type Files<'a> = &'a [(&'a str, Pe<'a>)];
        let cases: &[(&str, Files, bool, &str)] = &[
            (
                "imported",
                &[("Game.exe", imports(&["vulkan-1.dll"]))],
                true,
                "Vulkan driver on: Game.exe imports vulkan-1.dll",
            ),
            (
                "delay-loaded",
                &[(
                    "Game.exe",
                    Pe {
                        delay: &["VULKAN-1.dll"],
                        ..imports(&["d3d11.dll"])
                    },
                )],
                true,
                "Vulkan driver on: Game.exe imports vulkan-1.dll",
            ),
            (
                "a separate program beside a Direct3D one",
                &[
                    ("Game.exe", imports(&["d3d11.dll"])),
                    ("bin/vk/GameVk.exe", imports(&["vulkan-1.dll"])),
                ],
                true,
                "Vulkan driver on: bin/vk/GameVk.exe imports vulkan-1.dll",
            ),
            (
                "classed as Vulkan: the only API it names",
                &[(
                    "Game.exe",
                    Pe {
                        blob: TEXT,
                        ..imports(&["kernel32.dll"])
                    },
                )],
                true,
                "Vulkan driver on: the import scan classes the game as Vulkan",
            ),
            (
                "text only",
                &[(
                    "Game.exe",
                    Pe {
                        blob: TEXT,
                        ..imports(&["d3d11.dll"])
                    },
                )],
                false,
                "Vulkan driver off: Game.exe only names vulkan-1.dll; if the game uses Vulkan, \
                 `vulkan = true` under [platforms.macos] in its override file turns it on",
            ),
            (
                "a bundled loader only",
                &[
                    ("Game.exe", imports(&["d3d11.dll"])),
                    (
                        "vulkan-1.dll",
                        Pe {
                            blob: TEXT,
                            ..imports(&["kernel32.dll"])
                        },
                    ),
                ],
                false,
                "Vulkan driver off: nothing in the game folder imports vulkan-1.dll",
            ),
            (
                "a Direct3D 12 game with an upscaler's Vulkan library",
                &[
                    ("Game.exe", imports(&["d3d12.dll"])),
                    ("bin/upscaler_vk.dll", imports(&["vulkan-1.dll"])),
                ],
                false,
                "Vulkan driver off: this is a Direct3D game, and only a library in it, \
                 bin/upscaler_vk.dll, imports vulkan-1.dll; if the game uses Vulkan, \
                 `vulkan = true` under [platforms.macos] in its override file turns it on",
            ),
            (
                "a library, no Direct3D",
                &[
                    ("Game.exe", imports(&["opengl32.dll"])),
                    ("bin/render_vk.dll", imports(&["vulkan-1.dll"])),
                ],
                true,
                "Vulkan driver on: bin/render_vk.dll imports vulkan-1.dll",
            ),
            (
                "a library, DirectDraw 2D",
                &[
                    ("Game.exe", imports(&["ddraw.dll"])),
                    ("bin/render_vk.dll", imports(&["vulkan-1.dll"])),
                ],
                true,
                "Vulkan driver on: bin/render_vk.dll imports vulkan-1.dll",
            ),
            (
                "a library, main program unreadable",
                &[("bin/render_vk.dll", imports(&["vulkan-1.dll"]))],
                true,
                "Vulkan driver on: bin/render_vk.dll imports vulkan-1.dll",
            ),
            (
                "an installer beside a Direct3D game",
                &[
                    ("Game.exe", imports(&["d3d11.dll"])),
                    ("redist/VulkanSetup.exe", imports(&["vulkan-1.dll"])),
                ],
                false,
                "Vulkan driver off: nothing in the game folder imports vulkan-1.dll",
            ),
            (
                "Direct3D 12",
                &[("Game.exe", imports(&["d3d12.dll"]))],
                false,
                "Vulkan driver off: nothing in the game folder imports vulkan-1.dll",
            ),
        ];
        with_store(|tmp, rt| {
            for (i, (what, files, on, note)) in cases.iter().enumerate() {
                let tree = tmp.join(i.to_string());
                for (name, spec) in *files {
                    put(&tree, name, spec);
                }
                if !files.iter().any(|(name, _)| *name == "Game.exe") {
                    std::fs::write(tree.join("Game.exe"), "MZ").unwrap();
                }
                let d = decide(
                    &rt("winecx26/1"),
                    None,
                    Some(&tree),
                    Some(&tree.join("Game.exe")),
                );
                assert_eq!(d.on, *on, "{what}");
                assert_eq!(d.note.as_deref(), Some(*note), "{what}");
            }
        });
    }

    /// The names of installers and crash reporters are left out, but never the
    /// game's own program, however its info file spells it.
    #[test]
    fn the_games_own_program_counts_whatever_its_name() {
        with_store(|tmp, rt| {
            let tree = tmp.join("game");
            put(
                &tree,
                "Crashlands.exe",
                &imports(&["d3d11.dll", "vulkan-1.dll"]),
            );
            let on = |exe: &str| {
                let found = pe::importers_of(&tree, Some(&tree.join(exe)), pe::VULKAN_LOADER);
                found.program.is_some()
            };
            assert!(on("Crashlands.exe"));
            assert!(on("crashlands.EXE"));
            assert!(!on("Other.exe"));
            let exe = tree.join("Crashlands.exe");
            assert!(decide(&rt("winecx26/1"), None, Some(&tree), Some(&exe)).on);
        });
    }

    #[test]
    fn the_switch_beats_the_scan_and_other_engines_never_get_it() {
        with_store(|tmp, rt| {
            let tree = tmp.join("game");
            let exe = put(&tree, "Game.exe", &imports(&["vulkan-1.dll"]));
            let d3d = tmp.join("d3d");
            put(&d3d, "Game.exe", &imports(&["d3d11.dll"]));
            let switch = |value| Sourced {
                value,
                layer: Layer::User,
            };
            let on = |r: &str, s: Option<bool>, tree: &Path| {
                decide(&rt(r), s.map(switch).as_ref(), Some(tree), None)
            };
            assert!(!on("winecx26/1", Some(false), &tree).on);
            assert!(on("winecx26/1", Some(true), &d3d).on);
            assert!(on("winecx26/1+dxmt-v0.80", None, &tree).on);
            for r in ["winecx/24.0.7_7", "wine-staging/11", "gptk/3", "other"] {
                assert_eq!(on(r, None, &tree), Decision::default(), "{r}");
                let d = on(r, Some(true), &tree);
                assert!(!d.on, "{r}");
                assert!(d.warning.unwrap().contains("winecx26 only"), "{r}");
            }
            // Nothing is written for an engine that isn't in the list.
            let fw = rt("winecx/24.0.7_7").root.join("Frameworks");
            std::fs::create_dir_all(&fw).unwrap();
            std::fs::write(fw.join(LIBRARY), "mvk").unwrap();
            prepare(&rt("winecx/24.0.7_7"), None, Some(&tree), Some(&exe));
            assert!(!fw.join(DRIVER_FILE).exists());
        });
    }

    #[test]
    fn a_runtime_that_cannot_take_the_file_only_warns() {
        with_store(|tmp, rt| {
            let tree = tmp.join("game");
            put(&tree, "Game.exe", &imports(&["vulkan-1.dll"]));
            let rt = rt("winecx26/1+dxmt-v0.80");
            let d = prepare(&rt, None, Some(&tree), None);
            assert!(!d.on);
            assert!(d.warning.unwrap().contains("no Vulkan driver"));
            // The base's own dir gets it, whatever the derived one has.
            let fw = super::super::store::runtimes_dir().join("winecx26/1/Frameworks");
            std::fs::create_dir_all(&fw).unwrap();
            std::fs::write(fw.join(LIBRARY), "mvk").unwrap();
            let d = prepare(&rt, None, Some(&tree), None);
            assert!(d.on && d.warning.is_none(), "{d:?}");
            assert!(fw.join(DRIVER_FILE).is_file());
        });
    }

    #[cfg(unix)]
    #[test]
    fn the_driver_file_is_replaced_whole_and_never_through_a_link() {
        use std::os::unix::fs::{MetadataExt as _, PermissionsExt as _};
        let tmp = tempfile::tempdir().unwrap();
        let fw = tmp.path().join("Frameworks");
        std::fs::create_dir(&fw).unwrap();
        assert!(write_driver(&fw).is_err(), "no libMVK.dylib");
        std::fs::write(fw.join(LIBRARY), "mvk").unwrap();

        // A link where the file goes: replaced, its target untouched.
        let outside = tmp.path().join("outside");
        std::fs::write(&outside, "mine").unwrap();
        let path = fw.join(DRIVER_FILE);
        std::os::unix::fs::symlink(&outside, &path).unwrap();
        write_driver(&fw).unwrap();
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "mine");
        let meta = path.symlink_metadata().unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o400, 0o400);
        let v: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(v["ICD"]["library_path"], "./libMVK.dylib");
        assert_eq!(v["ICD"]["is_portability_driver"], false);

        // Right already: not written again.
        write_driver(&fw).unwrap();
        assert_eq!(path.symlink_metadata().unwrap().ino(), meta.ino());

        // Many at once, over a wrong file: whole content, nothing left over.
        std::fs::write(&path, "old").unwrap();
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| write_driver(&fw).unwrap());
            }
        });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), DRIVER_JSON);
        assert_eq!(std::fs::read_dir(&fw).unwrap().count(), 2);

        // A Frameworks that is a link isn't written through.
        std::fs::remove_file(&path).unwrap();
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&fw, &link).unwrap();
        assert!(write_driver(&link).is_err());
        assert!(!path.exists());
    }
}
