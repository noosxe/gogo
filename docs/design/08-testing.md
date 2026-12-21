# 08 — Testing strategy

Target: the engine and API layer are the risk surface — they get real coverage; the thin
frontend (clap wiring, tables) gets smoke tests.

## 1. Fixtures

All under `fixtures/`, **synthesized** — structure mirrors live captures, every value (md5s,
sizes, ids, urls) is fake:

| File | Mirrors | Used by |
|---|---|---|
| `checksum.xml` | live Hot Brass checksum doc (70-chunk layout shrunk to 4 chunks) | checksum parser, engine |
| `product.json` | products API entry with downloads/expanded_dlcs | catalog client |
| `downlink.json` | `{downlink, checksum}` response | downlink client |
| `library.json` | getFilteredProducts page (games-only product list) | library client |
| `sidecar-v1.json` | sidecar example (04 §5) | resume tests |

Regeneration note: `probe.sh` artifacts in `gogo-probe/` are the reference shapes — copy
structure, replace values (tokens/ids/md5s) before committing anything.

## 2. Unit tests (fast, no I/O)

| Module | Cases |
|---|---|
| `gog::checksum` | parse fixture; attribute order variance; missing chunks element; whitespace/text-content md5; BOM; `total_size`/`chunks` count mismatch → warn field; `available="false"` + `notavailablemsg` → skip outcome (review A2) |
| `engine::chunk` | planner invariants: contiguity, coverage 0..total_size-1, last partial, size < 1 chunk, exact multiple (property-based via `proptest` — ~1 dep, worth it) |
| `config` | 4-layer precedence matrix; rate grammar (accept/reject table); env parse errors; validation ranges; unknown TOML key → warning |
| `state::records` | build-id parse from filename; version equality; outdated() cheap vs strict; adopt-path decision table (04 §2 rules 1–5) |
| `auth` | redirect-URL code extraction (valid host/path, wrong host, missing code, extra params); store save/load/clear round-trip on a temp dir (file backend) |
| `gog::downlink` | response decode; redaction of URL in any error path |
| `output` | size formatting, table snapshot (insta? — plain assert on rendered string is enough) |

## 3. Integration tests (wiremock, in-process)

One mock server stands in for api.gog.com + CDN (Range support, scriptable status per path):

1. **Happy path**: product → downlink → checksum → CDN serves deterministic bytes;
   assert file bytes, sidecar gone, record written, events sequence
   (`PlanReady → FileStart → ChunkDone×N → FileDone → Done`).
2. **Resume**: drop connection after k chunks (wiremock can close mid-body); rerun;
   assert only remaining chunks requested (Range assertions on the mock), same final bytes.
3. **Corrupt chunk**: first GET of chunk 2 returns wrong bytes, retry returns right bytes;
   assert one retry (observed via Warn/event counters — attempts are in-memory, review C6), final md5 ok.
4. **Persistent corruption**: always-wrong chunk → exit 5, `.part` + both sidecars remain.
5. **416 / URL expiry**: 403 on first CDN call → re-resolve (assert 2nd downlink call) → OK.
6. **Extras 403**: bonus_content downlink 403 → Warn event, other files complete, exit 0.
7. **API 5xx then success**: backoff path (shrunk delays via config), one retry, success.
8. **401 → refresh → 200**: mock token refresh endpoint; bearer header updated (asserted).
9. **Disk full**: preflight sees tiny free space (mock `FreeSpace` impl — the fs4 call sits
   behind our trait, review D4) → exit 6, nothing written.
10. **Rate limit**: `limit = 1 MiB/s`, 4 MiB file, governor's injected clock (fake clock
    advances the limiter, wall-clock stays fast — review D5) → assert ≥ 4 s accumulated
    limiter wait; all chunks verified.

## 4. Property/soak extras

- Chunk planner vs random sizes: total spans always == [0, total_size).
- Sidecar round-trip: plan + bitmap save → load → identical state (incl. partial completion).

## 5. Live smoke (manual, opt-in)

`GOGO_LIVE=1 cargo test --test live -- --ignored` — read-only commands only (`whoami`,
`list`), real account. Never in CI, never writes. Mirrors `scripts/probe.sh` coverage as a regression
harness if GOG changes the API.

### 5.1 Launch tests in a VM (`mac-app` bundles, manual, opt-in)

Anything that **launches** a built `.app` or game runs in a throwaway Tart macOS VM,
never on the developer's Mac (launches steal focus): `scripts/vm-test.sh run X.app`
clones the `gog-golden` image, copies the bundle in, quarantines it like a browser
download, records `codesign --verify` / `spctl` verdicts, opens it via LaunchServices,
and after `--secs N` collects a screenshot, window list, Wine stdout/stderr, prefix logs
and the guest's Gatekeeper log, then deletes the clone. The guest has none of the
host's tools (no Homebrew, no Wine, Rosetta only because the golden image installs it),
so a pass also proves the bundle is self-contained. How-to, result layout and VM limits:
[docs/vm-testing.md](../vm-testing.md). Never in CI (needs Apple Silicon + a 25 GB image).

### 5.2 Gated tests

Every gated test is really checked in at least one CI job, or reports as ignored. A pass with
a `SKIP` line elsewhere is allowed only when another job checks it. #1175 tracks the tests
that don't meet this yet. A test that depends on something the machine may lack does one of
these:

- **Real data or a real build** (a gitignored capture, a built game): `#[ignore = "why"]`,
  and it fails when run without them (`--run-ignored all`).
- **A tool or filesystem feature the CI runner has** (the launcher's tools, shellcheck,
  `user.*` attributes): it skips with a line locally and fails when `CI` is set. The Nix
  build sandbox has no `CI`, so it skips there.
- **btrfs**: it runs in the `snapshots-btrfs` job, where `GOGO_TEST_BTRFS_REQUIRED=1` makes
  a missing btrfs a failure. Elsewhere without btrfs, the plain `test` and linux-e2e helper
  jobs included, it still **passes** (or, in Python, reports a skip) after a `SKIP` line:
  only `snapshots-btrfs` checks it.
- **A platform that can't run it**: `cfg`, or `ignore` with the reason, never an early return.

## 6. CI shape

- `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`
- `cargo nextest run` (unit + integration; wiremock binds 127.0.0.1 — no network needed)
- Tests rely on one process per test: many set the process-wide `GOGO_HOME`. Run them with nextest, not `cargo test`; the `gogo` Nix package's check phase does the same (`nextest` in `nix/app.nix`).
- The Nix packages are built with crane, in two derivations: the compiled dependencies (`cargoArtifacts`, built from stub sources, so it changes only with `Cargo.lock`, the manifests, the toolchain or nixpkgs), then the workspace on top, with the tests above in its check phase.
- CI has a private Nix binary cache for the jobs that build with Nix (`gui-package`, `nix-package`, the linux-e2e self-test), an S3-compatible bucket handled by `scripts/ci-nix-cache.sh`. It is for CI only: users build the packages themselves.
  - Every run reads it, with a read-only key. Only runs on `main` upload (package outputs, `cargoArtifacts`, vendored sources, the e2e tools), signed. The write key and the signing key are secrets of the `nix-cache-write` environment, which only `main` can use. ci.yml and ci-full.yml pass every cache secret to the called workflow by name, the environment's three too: without that they are empty in its jobs.
  - Without the secrets (forks, Dependabot) the jobs build uncached. A cache that is down or lacks a path never fails a job: Nix falls back to building, a failed setup is reverted with a warning, and a failed upload warns. The upload lists are in the script; each of its jobs checks on every run, PRs included, that its list still evaluates.
  - The bucket expires objects after 7 days. An expired path is a miss: it is built again, and the next run on `main` uploads it.
  - A pull request that keeps `Cargo.lock`, the manifests, the toolchain and nixpkgs gets its dependency builds from the cache; one that changes any of them builds them itself on every push.
- All commands run at the workspace root (01 §1); integration tests live in `crates/gogo-core/tests/` — the CLI is too thin to warrant its own suite, the TUI mirrors `list`/`info` rendering through core APIs. The GUI crates have their own suites (§7) and a path-filtered `gui` job (design 24 §7).
- Tests never reach the real sound devices (#1056). Cargo's runner is `scripts/dev-run.sh`, set in `.cargo/config.toml`. It guards every binary except the one `cargo run` executes, which sits directly in the profile directory. It matches test binaries by path: `deps/` up to Cargo 1.99, `build/<crate>/<hash>/out/` from 1.100. It recognizes the profile directory by Cargo's lock files, `.cargo-lock` or `.cargo-artifact-lock`, because Cargo 1.100 no longer creates `deps/` there (#1161). Anything else is guarded, so an unknown layout errs toward silence. The guard comes from `scripts/test-audio/env.sh`: `PULSE_SERVER` and `PIPEWIRE_REMOTE` at a dead socket, `PULSE_CLIENTCONFIG` (`autospawn = no`) and `ALSA_CONFIG_PATH` (null devices) from `scripts/test-audio/`, `SDL_AUDIODRIVER`/`SDL_AUDIO_DRIVER=dummy`, JACK told not to start a server and OpenAL set to its null driver. The runner is set for Linux and both macOS targets (`aarch64-apple-darwin`, `x86_64-apple-darwin`). It covers `cargo test` and `cargo nextest run`. `crates/gogo-core/tests/test_audio_guard.rs` fails when a test process lacks it (skipped only inside a Nix sandbox build, `NIX_BUILD_TOP` set and `IN_NIX_SHELL` unset: no sound server and no `.cargo/` there), and `scripts/tests/dev-run-audio-test.sh` checks the runner. Doctests don't go through the runner; none spawns a process. The e2e build phase gets the same env (`isolation_audio_build`), the e2e game phase has its own null sink, and `gui-headless.sh` has no sound path (its self-test pins that). On macOS the env is exported too, but CoreAudio ignores it (#1057); other targets have no runner.
- `cargo deny` (licenses/advisories; gog-warp git dep noted as Apache-2.0)
- Coverage informational (target: `engine` + `gog` ≥ 80% line coverage)
- Workflows: every job lives in `ci-jobs.yml`, called by `ci.yml` (PRs, pushes to `main`, a weekly run, manual runs) and `ci-full.yml` (the `ci:full` label). A `changes` job picks the jobs a PR needs from its changed paths: the Rust jobs (lint: fmt, clippy and cargo-deny; nextest on Linux and macOS) for anything but docs, Markdown, `scripts/`, `e2e/` and `nix/`; shellcheck for `scripts/`, `e2e/` and the e2e Nix; the other script jobs (`scripts/tests/host-pass-fake.sh` on macOS, the linux-e2e helper tests and self-test) for the same, less the GUI-only scripts (`gui-headless.sh`, the GUI dependency check and its tests); `nix-package` (`nix build .#gogo-linux-app`) for the CLI's packaging files under `nix/`. Changes to the workflows, `Cargo.toml`/`Cargo.lock`, `rust-toolchain.toml`, `deny.toml` or the flake run everything, as do the Sunday run, manual runs and `ci:full`. A push to `main` runs the jobs its changed paths need, by the same filters as a PR (the first push of a branch has no earlier commit and runs everything). `gui-headless` runs on a PR only when the GUI app, its model, shell, input, accessibility or skin crates, the headless runner or the dev shell change; `gui-lavapipe` only for the renderer crates and what their tests build with; `snapshots-btrfs` only for the snapshot and Linux-app code and its tests, the materialize test, and the e2e helper with its tests. A draft PR runs the cheap set only (lint, `test` and `gui` on Linux), and its result job is named `CI result (draft)`, so a draft commit never has the required `CI / CI result`: marking the PR ready (or `ci:full`) runs the rest and reports the required one. The result job doesn't run on a cancelled draft run (GitHub shows it as cancelled, not red), so a superseded draft run leaves no red check; no other run skips it. rustfmt, cargo-deny and clippy are one `lint` job (clippy only when non-GUI Rust code changed), and the heavy jobs (`test`, `gui` and the rest) start only after it succeeded or was not needed (a scheduled run doesn't wait for it). A nightly run (Monday to Saturday, 04:23 UTC) runs fmt and cargo-deny (an advisory needs no commit) and, when `main` has moved since the last successful scheduled run, `gui-headless`, `gui-lavapipe` and `snapshots-btrfs`. A failed nightly or Sunday run opens one issue labelled `ci-scheduled-failure`, or comments on it while it is open. `CI / CI result` always runs and is the only required check: it fails unless every needed job succeeded. A new job must be added to `changes`' outputs, `ci-result`'s `needs` and its loop, or it isn't enforced. There is no release build yet; it comes with a release workflow.
- The `snapshots-btrfs` job (Linux only) runs `crates/gogo-core/tests/snapshot_btrfs.rs` on real btrfs (design 20 §10.3), plus the `btrfs_*` build tests of `linuxapp_pipeline.rs`, the FICLONE test of `materialize.rs` and the e2e helper's subvolume test (§5.2). It loop-mounts a 1 GiB image with `sudo`, chowns it to the runner user and runs the tests unprivileged via `GOGO_TEST_BTRFS_DIR`, twice: without `user_subvol_rm_allowed` (the `rmdir` delete fallback) and with it (the ioctl delete). `GOGO_TEST_BTRFS_REQUIRED=1` turns "not on btrfs" skips into failures; `GOGO_TEST_BTRFS_IOCTL_ALLOWED=1` makes an `EPERM` from the delete ioctl one too. Runner kernel (checked on first run): Linux 7.0 (`-azure`), btrfs built in, loop mounts and `SNAP_DESTROY_V2` work; without `user_subvol_rm_allowed` the ioctl gets `EPERM`, and with it a read-only snapshot gets `EROFS` until its read-only flag is cleared (`destroy` does that first).

## 7. The desktop GUI (design 24, 25)

- **Headless only.** No test opens a window on the host. Rendering tests draw offscreen;
  window tests run in the headless compositor of `scripts/gui-headless.sh` (Linux) or the
  Tart VM (macOS, §5.1); real displays are a host pass.
- **Golden images** on vello_cpu: small committed PNGs (@1× and @2×) for a few routes of
  the built-in skins and an effects sheet, compared with a per-pixel tolerance. The ubuntu
  (x86_64) and macOS (arm64) runners differ in architecture and SIMD paths; one set of
  goldens serves both. A pixel's difference is the largest difference of its RGBA channels:
  more than 2 levels on at most 0.05% of pixels, none above 8, mean at most 0.1. Measured:
  the two runners draw identical pixels, and another SIMD level on x86_64 moves a pixel by
  at most 1. Fonts come from the bundled set, never the host's.
- **GPU tests** draw the same scenes on vello_gpu, offscreen, and compare against the CPU
  render: more than 4 levels on at most 0.5% of pixels, none above 8, mean at most 0.35.
  Measured on lavapipe: at most 4 levels, mean at most 0.154. The comparisons run only on a
  software adapter, where that tolerance was measured; `GOGO_GPU_ANY_ADAPTER=1` runs them on
  a hardware one, for a local or host pass. They skip when wgpu finds no
  adapter; the CI `gui-lavapipe` job (Mesa's software Vulkan, `nix develop .#lavapipe`)
  runs them with `GOGO_GPU_REQUIRED=1`, which fails instead.
- **Safety invariants** (design 26 §7, added in #557) each have a test named after them (`s5_…`), at the
  level that enforces them: the validator, the model or the interaction layer (design 25 §4).
- **Skin fixtures** are fictional (a made-up game, a made-up account) and live in
  `gogo-gui-testkit`; covers are procedural. Validator rules each have a failing fixture.
- **Model tests** use `FakeBackend`, which lives in `gogo-gui-model` behind its `fake`
  feature; nothing in the GUI's suites talks to GOG.

