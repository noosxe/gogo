# What the Rust packages (./app.nix, ./gui.nix) share: crane with the pinned
# toolchain, the source, the vendored dependencies and the settings that keep the
# toolchain out of the closure.
#
# Each package is built in two derivations: its compiled dependencies
# (`cargoArtifacts`, crane's `buildDepsOnly` on stub sources), then the
# workspace on top of them. The first changes only with Cargo.lock, the
# manifests, the toolchain or nixpkgs, so a binary cache can hand it to a build
# whose sources changed.
{
  pkgs,
  crane,
}:

let
  # Same pinned toolchain as the dev shell (nix/rust-toolchain.nix) — one
  # version everywhere, per the rule that toolchain bumps are deliberate.
  rustToolchain = import ./rust-toolchain.nix { inherit pkgs; };
  craneLib = (crane.mkLib pkgs).overrideToolchain (p: import ./rust-toolchain.nix { pkgs = p; });

  # Everything the dependency build and the package build must agree on: where
  # they differ, cargo recompiles dependencies in the second one.
  args = {
    # Keep in sync with [workspace.package] version in Cargo.toml.
    version = "0.1.0";
    strictDeps = true;

    # Only what cargo reads (#243): the workspace, gogo-core's build.rs input
    # (compat/) and the lockfile. Everything else (docs, scripts/, e2e/*.toml,
    # nix/, .cargo/ whose only runner is macOS dev signing) stays out, so
    # editing it doesn't change this derivation or rebuild gogo. Tracked files
    # only, as for any flake source; a new path the build reads must be added here.
    src = pkgs.lib.fileset.toSource {
      root = ../.;
      fileset = pkgs.lib.fileset.unions [
        ../Cargo.toml
        ../Cargo.lock
        ../crates
        ../compat
      ];
    };

    # Everything in the committed Cargo.lock. The git rev-pinned gog-warp also
    # gets a content hash, keyed by its `source` line in Cargo.lock: it is then
    # a fixed-output fetch, not one made while evaluating.
    cargoVendorDir = craneLib.vendorCargoDeps {
      cargoLock = ../Cargo.lock;
      outputHashes = {
        "git+https://github.com/playtron-os/gog-warp?rev=26c9e671589edf643fdb36678848f4420f9d3d41#26c9e671589edf643fdb36678848f4420f9d3d41" =
          "sha256-oBxFYqMpcQ2rGCMd3aMf7YdqUcQ+k2tuzbw3G0y034o=";
      };
    };

    # Panic locations in std/core point into the toolchain's rust-src
    # (`<toolchain>/lib/rustlib/src/…`), and Nix's reference scan would make
    # the whole ~1.5 GiB toolchain a runtime dependency (#183). Remap it to
    # rustc's usual virtual prefix.
    RUSTFLAGS = "--remap-path-prefix=${rustToolchain}=/rustc";

    # Fail the build if the toolchain gets into a closure anyway, so that neither
    # a package nor an uploaded dependency build carries it. In the dependency
    # build this sees only what Nix itself would: paths inside its compressed
    # `target` archive are invisible to both, so they bring nothing with them.
    disallowedReferences = [ rustToolchain ];

    # bindgenHook seeds clang with a piece of the derivation's own output path,
    # which would make the two derivations' bindgen inputs differ.
    NIX_OUTPATH_USED_AS_RANDOM_SEED = "gogoseed00";
  };

  # Cargo 1.100 writes the RUSTFLAGS above, store path included, into one
  # fingerprint JSON per compiled crate (and `.rustc_info.json` holds the
  # sysroot). The dependency build's `target.tar.zst` is compressed, but zstd
  # leaves stretches of it as raw bytes, so Nix's reference scan found the
  # toolchain in it and `disallowedReferences` rejected the output. Blank the
  # hash part of the store path in those files (same length) before they are
  # archived; the guard stays as it is. Cargo takes "fresh" from the fingerprint
  # hash file, not from this JSON, which is only read to explain a rebuild, and
  # it recreates `.rustc_info.json` as needed.
  depsArgs = {
    preInstall = ''
      toolchain_hash="$(basename ${rustToolchain})"
      toolchain_hash="''${toolchain_hash%%-*}"
      blank="$(printf '%*s' "''${#toolchain_hash}" "" | tr ' ' x)"
      rm -f "''${CARGO_TARGET_DIR:-target}/.rustc_info.json"
      grep -rlF --include='*.json' "$toolchain_hash" "''${CARGO_TARGET_DIR:-target}" \
        | while IFS= read -r f; do sed -i "s/$toolchain_hash/$blank/g" "$f"; done
    '';
  };
in
{
  # `args` is merged into each dependency build and each package build;
  # `depsArgs` only into each dependency build.
  inherit craneLib args depsArgs;
}
