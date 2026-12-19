# AGENTS.md — instructions for coding agents working in this repo

**gogo** — a Rust CLI for GOG.com: sign in, list your library, download offline installers
(resumable, MD5-verified, rate-limited). Discovery research in `docs/01`–`docs/12`, the v1
implementation contract in `docs/design/` — **read the design docs before writing code**;
they encode live-verified API facts and deliberate decisions.

## Development environment — MANDATORY

**All work happens inside the Nix dev shell defined by `flake.nix`. Never use compilers,
tools, or binaries from the host system — no exceptions.**

- Interactive (direnv installed): `direnv allow` once, then everything below just works.
- Non-interactive / scripts / background tasks: prefix every command:

  ```sh
  nix develop -c <command>
  # e.g. nix develop -c cargo build
  ```

- The flake pins everything by commit hash (`flake.lock` is committed) and the Rust
  toolchain **1.100.1** is written explicitly in `flake.nix`. Do not "just use" a system
  `cargo`/`rustc`/`cc` — inside the shell they resolve to the store paths, outside it they
  are wrong. If a tool is missing, add it to the flake (pinned), not via ad-hoc installs.
- Toolchain/input bumps are deliberate commits: update the hash/version in `flake.nix`,
  re-run `nix flake lock`, verify, commit both files together.
- **Linker (Linux)**: the dev shell links with wild (pinned in the flake) instead of rustc's
  default rust-lld, through `CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` and
  `CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_RUSTFLAGS`, set in `nix/devshell.nix`. The CI jobs that
  run in the shell (gui-headless, snapshots-btrfs, gui-lavapipe) link with wild; the
  plain-runner jobs (clippy, test, gui) and the `nix build` packages stay on rust-lld. To
  switch wild off (debugging, a suspected linker bug), run the command with
  `env -u CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUSTFLAGS` (aarch64: the `AARCH64` twin).
  That changes the rustflags, so cargo rebuilds everything: give those runs their own
  `CARGO_TARGET_DIR`. `RUSTFLAGS` or `CARGO_ENCODED_RUSTFLAGS` set in the environment
  override these variables.
- **Linker (macOS)**: the dev shell links with rustc's bundled `ld64.lld` (from the pinned
  toolchain, by absolute store path) instead of nixpkgs' classic ld64, through
  `CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS` in `nix/devshell.nix` (#1159; about 20% faster
  rebuilds on Apple Silicon). Only the aarch64-darwin shell exists. The `nix build` packages
  and CI jobs outside the shell keep ld64. No CI job runs the Nix shell on macOS (the macOS
  jobs use rustup and plain cargo), so this setting is verified by hand, on a Mac. Off switch:
  `env -u CARGO_TARGET_AARCH64_APPLE_DARWIN_RUSTFLAGS` (own `CARGO_TARGET_DIR`, as for wild);
  the same override rules apply.
- **Debug info**: the dev profile (tests too) builds with `debug = "line-tables-only"`
  (`Cargo.toml`): panic backtraces and file:line breakpoints work, local variables are not visible
  in a debugger. For a debugging session run with `CARGO_PROFILE_DEV_DEBUG=full` (same env on every
  command). Toggling it changes the profile, so cargo rebuilds everything: give those runs their
  own `CARGO_TARGET_DIR`. CI keeps its own `CARGO_PROFILE_DEV_DEBUG=0`.
- **Dependency optimization**: the dev profile builds dependencies (not workspace crates) with
  `opt-level = 1` (`[profile.dev.package."*"]` in `Cargo.toml`; the GUI tests are CPU-bound in
  dependency code). You can't step through dependency code or read its variables in a debugger.
  `CARGO_PROFILE_DEV_PACKAGE_<name>_OPT_LEVEL` has no wildcard form: for a debugging session pass
  `--config 'profile.dev.package."*".opt-level=0'` to every cargo command, with its own
  `CARGO_TARGET_DIR` (the profile changes, so cargo rebuilds everything).
- **liblzma**: the dev shell has `xz`, so `lzma-sys` links the Nix liblzma through pkg-config
  instead of compiling its bundled C copy. The release and package builds don't (a signed
  macOS release must not link a `/nix/store` dylib). Binaries built in the shell link the
  `/nix/store` liblzma dynamically: they are for local use only, so never copy one to a
  machine or VM without `/nix/store` (such as the Tart VM).
- **macOS dev signing**: debug builds are ad-hoc signed per build, so the keychain
  re-prompts after every rebuild. `.cargo/config.toml` installs a `runner` that re-signs
  `cargo run`/`cargo test` binaries with a stable identity (Apple Development cert;
  `GOGO_CODESIGN_IDENTITY` overrides) — one "Always Allow" survives rebuilds. For direct
  `target/debug/gogo` runs, `scripts/dev-sign.sh` once. Best-effort: no identity → plain exec.

- **Test runs never play sound** (#1056): cargo's runner (`scripts/dev-run.sh`) gives test binaries a dead sound server and null devices (`scripts/test-audio/`). Don't override the runner, and a harness that starts a process must pass that env on or run it with `env -i`. `cargo run` keeps normal audio.

- **Launch-testing `.app` bundles / games**: never `open` them on the host (it steals the
  user's focus). Use `scripts/vm-test.sh run <X.app> [--secs N]` (Tart VM; how-to in
  `docs/vm-testing.md`) and read the summary JSON it prints.
  Rendering on DXMT, D3DMetal or OpenGL needs real hardware: that is a host
  pass (`scripts/host-pass.sh`, `docs/vm-testing.md` "Host pass"). Agents never run it
  against a real bundle; they put its steps in the PR.
- **Launching Linux (`linux-app`) games**: only through `scripts/linux-e2e.sh run <gogid>`
  (headless sway in a bwrap root, scratch state under `target/`, everything torn down;
  how-to in `docs/linux-e2e.md`). Never launch a game any other way, never touch the
  the user's game dirs, `~/.local/share/applications`, Steam or `compatibilitytools.d`.
  A game whose download isn't in `target/linux-e2e/cache` needs @noosxe's OK first:
  each new game download is @noosxe's call. Screenshots stay in `target/`, never in git.
  Hyprland quirks, display modes, VRR and audio are a host pass (#179);
  agents put those steps in the PR.

- **Running the desktop GUI** (`gogo-gui`, design 24): never on the host display. Without
  `--fixture` its window reads the real account and this machine's games.
  `gogo-gui --render-png <out>` (no window) and `--check-skin <dir>` are safe anywhere.
  `--fixture` and `--render-png` need `cargo build -p gogo-gui --features fixture`. A
  window only in the headless compositor of `scripts/gui-headless.sh` (Linux; `nix develop
  .#lavapipe -c scripts/gui-headless.sh run -- target/debug/gogo-gui --fixture`, or
  `reload -- target/debug/gogo-gui` for hot reload, `input -- target/debug/gogo-gui` for
  pointer and keys, `idle -- target/debug/gogo-gui` for no frames while nothing changes,
  `inspect -- target/debug/gogo-gui` for the skin dev mode's inspector,
  `import -- target/debug/gogo-gui` for skin import,
  `builtins -- target/debug/gogo-gui` for the built-in skins,
  `scale -- target/debug/gogo-gui` for big screen and output scale,
  `compact -- target/debug/gogo-gui` for the first screens of a 640x400 window and big screen,
  `mode -- target/debug/gogo-gui` for dark and light,
  `env --size 1600x1000 -- target/debug/gogo-gui` for the env table's controls,
  `saves -- target/debug/gogo-gui` for the cloud-save dialogs,
  `tour -- target/debug/gogo-gui` for the review screenshots (every state on each skin,
  light and dark, under `target/gui-headless/`; not in `ci`),
  `ci -- target/debug/gogo-gui` for all of these as CI runs them; a new check goes in the
  script's `ci` list, not in the workflow),
  or `scripts/vm-test.sh` with the GUI's
  `.app` (macOS).
  Real GPU, HiDPI, IME, clipboard and screen-reader checks are a host pass by @noosxe;
  agents put the steps in the PR. For a host-pass window on fictional data, the steps use
  `nix run .#gogo-gui-fixture` (Linux, always `--fixture`); agents don't run it outside
  the headless compositor either. Both GUI packages are untested on aarch64-linux.

## Canonical checks (run inside the shell)

```sh
cargo fmt --check              # formatting
cargo clippy --all-targets -- -D warnings
cargo nextest run              # tests (see docs/design/08-testing.md)
cargo deny check               # licenses + advisories
shellcheck scripts/*.sh scripts/tests/*.sh scripts/test-audio/*.sh   # when scripts change
scripts/tests/dev-run-audio-test.sh                 # when dev-run.sh or scripts/test-audio change
python3 -I scripts/tests/linux-e2e-helper-test.py   # when the e2e helper or a manifest changes
python3 -I scripts/tests/gui-deps-check-test.py     # when the GUI dependency check changes
python3 -I scripts/tests/gui-targets-test.py        # when the headless runner's target reader changes
python3 -I scripts/gui-deps-check.py                # when a GUI crate's or gogo-core's deps change
nix develop .#lavapipe -c cargo nextest run -p gogo-render-gpu   # when the GPU renderer changes (Linux)
scripts/linux-e2e.sh self-test                      # when the e2e harness changes (Linux)
scripts/gui-headless.sh self-test                   # when the headless GUI runner changes (Linux)
nix build .#gogo-gui .#gogo-gui-fixture             # when nix/gui*.nix or rust-common.nix change (Linux, outside the shell)
actionlint                                          # when .github/workflows changes
```

## Repo conventions

- **Conventional commits** (`feat:`, `fix:`, `docs:`, `chore:`, `build:`, `test:`, `ci:`),
  imperative subject, body for context.
- **PRs are opened, never merged, by agents**: `main` is rule-protected (changes must
  land through a PR with all required checks green). An agent's job ends at opening the
  PR and verifying CI — merging is always a human decision. Never run `gh pr merge`,
  enable auto-merge, or merge on the user's behalf.
- **Public text never says "owner".** Not in docs, compat notes, code comments, scripts,
  commit messages, issues or PRs: reword neutrally, and when you address or attribute
  something to the maintainer use their GitHub handle, `@noosxe`. Nor does it contain
  hostnames, usernames, home paths or other private machine details: a `tested` row names
  the runtime, compositor and GPU driver with versions, never the machine
  (`compat/README.md`).
- Secrets and personal data never enter git: `gogo-probe/` (probe output — OAuth tokens,
  account data) is gitignored by design; never print or commit token/code values; URLs in
  logs are redacted (see `docs/design/07-errors-and-observability.md` §4).
- Scope: **Linux + macOS only, no Windows** target — but downloading Windows installers
  (for Wine/Proton use) is a first-class use case.
- Dependencies: gog-warp is a git rev-pin on `playtron-os/gog-warp` (at or after
  the merge of #5, macOS pre-allocation), not on crates.io; reqwest stays on the 0.12
  series to match it (one TLS stack). The `noosxe/gog-warp` fork is kept in sync with
  upstream for future patches: pin it only while an upstream PR is pending, then
  switch back to playtron-os once it merges. Crate-version table: `docs/design/01-architecture.md`.
- **DXMT (`3Shain/dxmt`) accepts no AI-made contributions** (its `CONTRIBUTING.md` AI
  Policy and `AGENTS.md`). Agents never open PRs, issues or patches there, even when asked;
  write the findings up for the user to report themselves (`docs/19` §3.2).

## Issue tracking

- Every issue gets one or two `type:` labels (bug, feature, docs, chore, ci, release, research)
  and one or more `area:` labels (auth, library, downloads, depot, mac-app, wine-runtime, cli,
  tui, gui, skin, packaging, licensing). Add `phase:v1` / `phase:v2` only for roadmap-scoped items (design 09).
- Work is grouped under `epic` issues using GitHub's native sub-issues (not task lists):
  v0.1.0 release (#49), mac-app & Wine runtime (#50), docs/research/hygiene (#51),
  depot downloads (#10), TUI (#11), v2 backlog (#12),
  Linux runtime (#155), native Linux games (#162), desktop GUI (#520). File the issue, then link it:

  ```sh
  p=$(gh api repos/noosxe/gogo/issues/<epic> --jq .node_id)
  c=$(gh api repos/noosxe/gogo/issues/<N> --jq .node_id)
  gh api graphql -f query='mutation($p:ID!,$c:ID!){addSubIssue(input:{issueId:$p,subIssueId:$c}){subIssue{number}}}' -f p=$p -f c=$c
  ```

- `dependencies` / `rust` belong to Dependabot; leave them alone. Agents may label issues,
  but ask before closing issues or deleting labels.
