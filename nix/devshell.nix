# The gogo development shell (AGENTS.md: all work happens inside this shell —
# never use compilers, tools, or binaries from the host system).
#
# Content only: the nixpkgs pin and the rust-overlay wiring live in flake.nix,
# which assembles `pkgs` per system and imports this file.
{
  pkgs,
  # Linux: make Mesa's software Vulkan (lavapipe) the only Vulkan device, for
  # the GPU renderer's tests (design 24 §7).
  lavapipe ? false,
}:

let
  # Pinned toolchain — single source of truth in ./rust-toolchain.nix.
  rustToolchain = import ./rust-toolchain.nix { inherit pkgs; };
  guiLibraryPath = pkgs.lib.makeLibraryPath [
    pkgs.wayland
    pkgs.libxkbcommon
    pkgs.vulkan-loader
    pkgs.libglvnd
    pkgs.fontconfig
    # winit and softbuffer on X11.
    pkgs.libx11
    pkgs.libxcb
    pkgs.libxcursor
    pkgs.libxi
    pkgs.libxrandr
  ];
in
pkgs.mkShell {
  packages = [
    rustToolchain           # rustc, cargo, rustfmt, clippy, rust-src
    pkgs.rust-analyzer      # LSP
    pkgs.cargo-nextest      # test runner      (design 08 §6)
    pkgs.cargo-deny         # license/advisory (design 08 §6)
    pkgs.git
    pkgs.just               # task runner (smoke scripts, CI shorthands)
    pkgs.pkg-config
    pkgs.xz                 # liblzma for pkg-config: lzma-sys links it instead of compiling its bundled C copy
    pkgs.stdenv.cc          # C compiler for ring/asm builds — from nixpkgs, never system
    pkgs.jq                 # scripts/vm-test.sh JSON (tart list, run summary)
    pkgs.shellcheck         # lint for scripts/*.sh
    pkgs.actionlint         # lint for .github/workflows/*.yml
    pkgs.innoextract        # unpack GOG offline installers for PE-scan research (docs/22 §7), never run
  ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [
    pkgs.libiconv           # some crates still want it on macOS
  ] ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
    pkgs.btrfs-progs        # mkfs.btrfs for the snapshots-btrfs CI job's image (design 20 §10.3)
    pkgs.openssl            # gog-warp's reqwest keeps default native-tls → openssl-sys on Linux
    pkgs.rustPlatform.bindgenHook # libclang for gog-warp's xdelta3 bindgen (macOS finds Xcode's)
    pkgs.wild               # the linker (ld.wild on PATH), see `env` below
  ];

  env = {
    RUST_SRC_PATH = "${rustToolchain}/lib/rustlib/src/rust/library";
  } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
    # Link with wild instead of rustc's default rust-lld (about 20% faster
    # incremental rebuilds on this workspace, #1094). Per-target variables, so
    # macOS (it keeps its own linker) and CI jobs outside this shell are
    # untouched. Without `--target`, they also apply to build scripts and
    # proc-macros, which link with wild too. gcc takes the last `-fuse-ld`, so
    # this wins over the `-fuse-ld=lld` rustc passes. Off switch: see AGENTS.md.
    CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=wild";
    CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS = "-C link-arg=-fuse-ld=wild";
  } // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isDarwin {
    # Link with rustc's bundled ld64.lld instead of nixpkgs' classic ld64 (about
    # 20% faster rebuilds on Apple Silicon, #1159). Absolute store path of the
    # pinned toolchain, so nothing depends on the host. Per-target variable, so
    # CI jobs and `nix build` packages outside this shell are untouched. The flake
    # exposes aarch64-darwin only. `-fuse-ld=<path>` stays (not clang's newer
    # `--ld-path`): it is what was measured on a Mac, rustc passes it as-is.
    # Off switch: see AGENTS.md.
    CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS = "-C link-arg=-fuse-ld=${rustToolchain}/lib/rustlib/aarch64-apple-darwin/bin/gcc-ld/ld64.lld";
  } // pkgs.lib.optionalAttrs lavapipe {
    VK_DRIVER_FILES = "${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json";
    # Or wgpu could pick the host's GL instead.
    WGPU_BACKEND = "vulkan";
  };

  # The desktop GUI (design 24 §5, §7): winit dlopens wayland and libxkbcommon
  # (and the X11 libraries on X11), wgpu dlopens the Vulkan loader and libEGL
  # (libglvnd, for its GL fallback), fontique reads fontconfig. Prepended in the hook, so a library path set
  # outside the shell survives. WAYLAND_DISPLAY and DISPLAY stay set: this
  # shell is used interactively, and agents run the GUI only through its
  # headless tools (AGENTS.md).
  shellHook = pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
    export LD_LIBRARY_PATH="${guiLibraryPath}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
  '' + ''
    echo "[gogo devshell] $(rustc --version)"
  '';
}
