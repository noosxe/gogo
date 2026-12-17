# 24 — Desktop GUI: architecture (#520)

Status: **accepted** (2026-11-25; decisions 1–12 in §1 accepted as recommended). Nothing
is built yet; the port order is §8 and the epic is #520. Numbers marked *measured* come
from a prototype built before this design (2026-11, Linux, a discrete NVIDIA GPU and Mesa's
lavapipe), the same crates and versions as §3. The app layer is design 25. The skin contract
is design 26, the skin format design 27 and the renderers design 28 (all three added in
#557).

Naming: "decision N" is a numbered item of §1. "PR B1", "PR D1" and so on are the port
order's PRs (§8), never decisions.

gogo gets an official desktop GUI for Linux and macOS with **real skins**: not colour
themes, but declarative files that decide layout and look. The app owns the data, the
actions, the routes and an unskippable safety flow. Skins decide *where* and *how*.

```mermaid
flowchart LR
  core["gogo-core"] --> model["App model<br/>sources · actions · safety flow"]
  skin["Skin (KDL, data only)"] -- "binds / invokes by name" --> model
  model --> engine["Engine<br/>IR → layout → scene"]
  skin --> engine
  engine --> r["Renderer<br/>vello_gpu · vello_cpu"]
```

## 1. Decisions

1. **Our own engine, not a toolkit.** A prototype rendered the same three skins (a calm
   default, an effect-heavy "Instrument" skin and a flat "Slab" skin) from one KDL file
   in three candidates: our own engine on taffy + parley + vello, egui, and Slint.
   - **Why ours:**
     - It drew the full effect list best: shadow, inner shadow, glow, text bloom,
       gradient, noise, scanlines, reflection and backdrop blur.
     - HiDPI is exact.
     - It had the best text.
     - It is the reference for layout.
     - Its frame times were the best (§6).
     - It brings no toolkit dependency.
   - **egui** scored slightly higher overall, because it ships text input, scrolling and
     popups that we have to build ourselves. But its CPU path needs our own work for the
     effects, and skins would always be translated into immediate-mode calls.
   - **Slint** was last. Skins would have to be translated into `.slint`. Its licences are
     GPLv3, which doesn't fit gogo's MIT/Apache-2.0, or a royalty-free licence that is
     unclear about apps that let third parties write UI. And it is a toolkit with a
     paid commercial edition to depend on.
   - **The cost** is that a v1 has to build what a toolkit would have given: text input
     and IME, scrolling, popups, focus traversal, AccessKit wiring and damage tracking.
     Sub-issues of #520 track each one.
2. **Many small crates (§2), split along the seams we expect to swap.** taffy, parley,
   vello and accesskit break their APIs on most minor releases. Each lives behind one
   crate, so a bump or a replacement touches one place.
3. **A separate `gogo-gui` binary and nix package.** The `gogo` CLI, and anyone who only
   installs it, gets no wgpu, winit or font stack. Only `gogo-gui` depends on `gogo-core`
   (01's "core depends on no frontend" rule, extended).
4. **The GPU renderer is vello_gpu, and the no-GPU renderer is vello_cpu.**
   - vello_gpu is linebender's renderer meant for production GPU use. Compute `vello` is now
     marked experimental, and vello_gpu ran about 2× faster than it in the prototype (§6).
   - vello_gpu and vello_cpu share one filter model (blur, drop shadow), which covers most
     of the effect list natively. Backdrop blur is ours on both (design 28 §3).
   - vello_cpu is the reference for golden tests, and the fallback when no GPU adapter
     works.
5. **The windowed no-GPU path presents through `softbuffer`.** When the GPU stack is
   broken, wgpu can't be relied on to present a CPU frame either.
6. **The scene speaks kurbo/peniko.** Both renderers already use these geometry and colour
   types. A renderer outside linebender would need only a thin conversion.
7. **Exact pins for the GUI stack, upgraded as one batch.**
   - These crates are pinned with `=`: vello_gpu / vello_cpu / parley / peniko / kurbo /
     wgpu, winit / accesskit / accesskit_winit, and taffy.
   - They move in lockstep: vello pins a wgpu major, and accesskit_winit pins winit 0.30.
     Upgrades are deliberate PRs, never Dependabot one-offs.
8. **Popups are our own small layer stack, modelled on understory.** We don't depend on
   `understory_overlay`/`understory_anchor` 0.1; they are weeks old. Copying the design is
   cheap.
9. **Linux: Wayland and X11.** winit's adwaita client-side decorations stay on, so GNOME
   windows get a title bar. That pulls in `ttf-parser`, which carries an unmaintained-crate
   advisory; it gets a `deny.toml` ignore with a "revisit when" note. Our own decorations
   would be real work for a small gain.
10. **Fonts are bundled.** Noto Sans (variable, so `wdth` works) and JetBrains Mono, both
    SIL OFL 1.1, ship with their licence texts. System fonts are a fallback only, for
    glyphs the bundled set lacks. Rendering and golden tests are then identical across
    machines, at about 1.9 MB (Noto Sans 1.58 MB, JetBrains Mono 0.29 MB: one variable
    file each, from the pinned nixpkgs). Noto Sans covers Latin, Greek and Cyrillic; the
    system fallback (`gogo-ui-text`'s `system-fonts` feature, never on in tests) covers the rest.
11. **Golden PNGs are committed and compared with a tolerance on vello_cpu** (08 §7). Pixels
    catch effect and font regressions that structural snapshots miss.
12. **GUI CI is path-filtered** (§7), with a lavapipe job for the GPU renderer.

## 2. Crates

`gogo-ui-*` is the generic engine: it knows nothing about gogo, GOG or the contract.
`gogo-skin*` is the skin format and its data. `gogo-gui*` is the gogo-specific app.

| Crate | Purpose | Public surface (sketch) | External deps |
|---|---|---|---|
| `gogo-contract` | The skin contract (design 26) as typed data, no I/O | `ContractVersion`, `Value` and the contract types, source and action catalogues (`ActionSpec {params, kind, tier}`), routes and sections, app widgets with parts/variants/depth, semantic tokens, invariant ids | — |
| `gogo-skin` | The skin format (design 27): load, validate, bind | `SkinPackage::{load, from_files} -> Result<SkinPackage, Report>`, `Report` of `Finding`s (miette `Diagnostic`s with a stable `Code` and a `Level`), `Manifest`, the `ast` with each node's `Resolved` contract specs, `expr::{parse, eval, Scope}` (data lookup); `SkinPackage::bind_traced` (the same tree with its `Provenance`, design 27 §9.1), `SkinPackage::bind(route, &Binding) -> Result<Bound, BindError>` and `bind_with_fallback`, with `Binding {scope: &dyn Scope, ui: &UiState, mode, default}`, `Bound {tree, actions: ActionTable, widgets, fallbacks}`, `UiState` (the values of the skin's own `ui` variables) | kdl, miette, thiserror |
| `gogo-ui-ir` | The resolved tree: the boundary between "a skin" and "an engine" | `Tree` (an arena keyed by stable path ids; `NodeId`), `Node`, `Kind::{Box, Text, Image, Icon}`, `LayoutStyle`, `Paint`, `Effect`, `TextStyle`, `Role`/`A11y`, `ActionRef(u32)`, `DrawnBy::{Skin, App(AppPart {WidgetId, PartId})}` (all ids opaque to the engine) | — (optional `serde`) |
| `gogo-ui-text` | Fonts, shaping, line breaking, the edit buffer | `FontSet::{bundled, with_system_fallback}`, `FontSet::layout -> TextLayout` (`break_lines`, `ellipsize`, `size`, `hit`, `runs`), `GlyphRun`, `EditBuffer` (a one-line field over parley's `PlainEditor`: selection, composition, our undo; never for a secret) and `TextLayout::{caret_rect, selection_rects, scroll_for}` for the scene to draw the IR's `TextMarks` | parley, fontique |
| `gogo-ui-layout` | IR → taffy → positioned boxes | `layout(&Tree, &mut FontSet, Viewport, &Scroll) -> Result<Laid, LayoutError>`, `Laid::{rect, content, text, hit, order}`, `Scroll` (offsets as input). Layout is in logical px; there is no scale argument, because the renderer applies the scale (design 28 §1). A tree with a table column that fits its content (`LayoutStyle::fit_col`, design 27 §5.4) is solved twice, the second time with that column's width set; any other tree once | taffy |
| `gogo-ui-scene` | The display list and the `Renderer` trait | `DisplayList`, `Op`, `build(&Tree, &Laid, &SceneState)`, `ImageId`/`ImageKey`/`ImageStore`, `trait Renderer` + `Surface`, `icons` (the icon names and paths; an unknown name draws nothing) | kurbo, peniko |
| `gogo-render-cpu` | vello_cpu renderer | `CpuRenderer: Renderer`, `render_to_rgba` | vello_cpu |
| `gogo-render-gpu` | vello_gpu renderer on wgpu | `GpuRenderer: Renderer`, `GpuSurface`, readback; a pipeline cache later (#540) | vello_gpu, wgpu, glifo |
| `gogo-ui-interact` | Input → intents: hit-testing, focus, key routing, layer and popup stack, popup placement, input provenance, scroll offsets (design 25 §4) | `Interaction::{handle, sync, focus, focus_visible, latest, offsets}`, `Frame`/`Layer`, `PopupStack`, `place`, `Input`, `Intent`, `InputProvenance`, `FocusOrder` | — |
| `gogo-ui-a11y` | IR + layout → AccessKit tree; requests → input for `gogo-ui-interact` | `A11yTree::{new, update, map_request}` | accesskit |
| `gogo-ui-shell` | The window: winit loop, surfaces, frame pacing, damage, IME, clipboard, platform a11y, hot-reload watching | `Shell::{new, waker, run(app, RendererChoice)}`, `ShellApp` (frames, `input`, the accessibility tree and requests), `Waker`, `WindowRenderer`, `PixelRenderer`, `WindowTarget` | winit, accesskit, accesskit_winit, notify, softbuffer; smithay-clipboard (Wayland), arboard (X11, macOS) |
| `gogo-gui-model` | The app layer (design 25): sources, dispatch, the safety flow, jobs | `Model`, `trait Backend`, `SourceStore`, `SafetyFlow`, `JobTable`, its own `Invocation` and `Effect` types (`gogo-gui` translates them from and to the engine's), `FakeBackend` behind the `fake` feature; later, the persistence of each skin's `ui` values | — |
| `gogo-skins` | Built-in skins as data | `builtin()`, `default()`: each skin as a name and a static list of `(path, bytes)` embedded with `include_bytes!`, the shape `SkinPackage::from_files` takes. The Default skin is `crates/gogo-skins/skins/default/` | — |
| `gogo-gui` | The binary: wires gogo-core in, owns the tokio runtime, picks a renderer | bin `gogo-gui`, `CoreBackend: Backend` | tokio, image (`jpeg`, `webp`); zbus (Linux) |
| `gogo-gui-testkit` | Test support, dev-dependency only | `FixtureScope` (a skin scope over `gogo-gui-model`'s fixture data), `covers`, golden compare, headless render | png |

Built-in skins and bundled fonts live under `crates/`, because the nix package's source
fileset is `Cargo.toml`, `Cargo.lock`, `crates/` and `compat/` (`nix/app.nix`).

### 2.1 Dependency rules

1. `gogo-core` depends on no GUI crate. Only `gogo-gui` depends on `gogo-core`.
2. `gogo-contract`, `gogo-ui-ir`, `gogo-skin` and `gogo-skins` depend on no layout, text,
   render, window or async crate.
3. `gogo-render-*` depend only on `gogo-ui-scene` and their backend libraries. They never
   see the IR, a skin, the contract, winit or each other.
4. `gogo-ui-shell` knows the `Renderer` trait, not a renderer: `gogo-gui` injects them.
5. `gogo-gui-model` depends only on `gogo-contract`. No IR, skin, renderer, winit or tokio.
6. No `gogo-ui-*` crate names gogo concepts. `ActionRef` is an opaque id to the engine.
7. `gogo-gui-testkit` is only ever a dev-dependency.

CI checks these rules with `cargo metadata` (§7).

```mermaid
flowchart TD
  contract[gogo-contract]
  ir[gogo-ui-ir]
  skin[gogo-skin]
  skins[gogo-skins]
  text[gogo-ui-text]
  layout[gogo-ui-layout]
  scene[gogo-ui-scene]
  cpu[gogo-render-cpu]
  gpu[gogo-render-gpu]
  interact[gogo-ui-interact]
  a11y[gogo-ui-a11y]
  shell[gogo-ui-shell]
  model[gogo-gui-model]
  gui[gogo-gui]
  core[gogo-core]
  tk[gogo-gui-testkit, dev-only]
  skin --> contract
  skin --> ir
  text --> ir
  layout --> text
  scene --> layout
  cpu --> scene
  gpu --> scene
  interact --> layout
  a11y --> interact
  shell --> scene
  shell --> a11y
  model --> contract
  gui --> shell & skin & skins & model & cpu & gpu & core
  tk -.-> skin & model & cpu
```

### 2.2 What each seam lets us swap

| Seam | Swap |
|---|---|
| contract ↔ skin | The format can change without touching the contract, the model or the engine |
| skin → IR | The engine sees only the IR. App-owned widgets are built as IR by the app, and the engine is tested without KDL |
| text, layout | parley and taffy releases, or replacements, stay in one crate each |
| scene + `Renderer` | GPU ↔ CPU at runtime. A future renderer is a new crate. Golden tests need no GPU |
| render-gpu as its own crate | A CPU-only build carries no wgpu, naga or shader tooling |
| interact, a11y | Input policy, and AccessKit's lockstep bumps, stay out of the window code. Both are testable without winit |
| shell | winit 0.30 → 0.31 touches one crate. A headless shell drives the same `ShellApp` |
| model ↔ `Backend` | `FakeBackend` (in `gogo-gui-model`, behind the `fake` feature) serves tests, skin dev mode and screenshots. The safety flow is tested without gogo-core or a window |

Not split, on purpose:
- Binding and the expression language stay inside `gogo-skin`. They walk the KDL AST and
  change whenever the format does.

## 3. Library stack

Versions are the ones the prototype ran, pinned with `=` (decision 7). The 01 §5 table lists
them under "GUI".

| Layer | Crate | Version | Note |
|---|---|---|---|
| Layout | taffy | 0.16.0 | Flex, grid, block, absolute insets and measure callbacks. Pitfalls: since 0.15 insets are ignored unless `position` is set explicitly; `add_child` doesn't detach (it panics later); `remove` is quadratic |
| Text | parley + fontique | 0.13.0 | HarfRust shaping, skrifa fonts, variable axes, OS fallback (off in `gogo-ui-text`'s default features; its `system-fonts` feature turns it on). `PlainEditor` gives selection, motion and IME composition; undo, clipboard and AccessKit wiring are ours (parley 0.13 has no AccessKit support) |
| GPU render | vello_gpu (+ vello_common) on wgpu | 0.4.0 / 30.0.2 | No compute shaders; native blur and drop-shadow filters. Beta caveats are in design 28 §5 |
| Glyphs (GPU) | glifo | 0.5.0 | vello_gpu's glyph builder takes its glyph type without re-exporting it |
| CPU render | vello_cpu | 0.4.0 | Single-threaded: filters panic in its multithreading mode today |
| Windowing | winit | 0.30.13 | Move to 0.31 once accesskit_winit supports it |
| Accessibility | accesskit + accesskit_winit | 0.25.2 / 0.34.2 | AT-SPI on Linux, NSAccessibility on macOS. Pinned together |
| Skin files | kdl + miette | 6.7.1 / 7.6.0 | The only KDL v2 parser; errors are miette diagnostics with spans |
| Hot reload | notify | 9.0.0 | CC0-1.0: not yet in `deny.toml`'s allow-list; PR B1 adds it |
| Present (no GPU) | softbuffer | 0.4.8 | decision 5; features `x11`, `x11-dlopen`, `wayland`, `wayland-dlopen` (no `kms`) |
| Clipboard | smithay-clipboard / arboard | 0.7.3 / 3.7.0 | Wayland via `wl_data_device` (works on GNOME, which lacks the data-control protocols); arboard on macOS |
| Images | image (`jpeg`, `webp` only) | 0.25.10 | Decode limits, and `catch_unwind` around decoders for cover art |
| Desktop settings (Linux) | zbus | 5.19.0 | `gogo-gui` only: the settings portal's reduced-motion preference (design 25 §9). Already in the graph through AccessKit and the keyring |

Licences:
- Everything on this path is permissive. The vello_gpu shader build tooling (wesl,
  lalrpop and friends) is MIT/Apache.
- The one new licence for `deny.toml` is CC0-1.0, for notify. PR B1 adds it to the allow-list.
- The full graph is about 400 crates across all targets.

## 4. Renderer selection

1. On start, `gogo-gui` asks wgpu for an adapter. Vulkan and GL on Linux, Metal on macOS.
2. If one is found and vello_gpu builds its pipelines, the GPU renderer is used.
3. Otherwise it falls back to vello_cpu presented through softbuffer.
4. `GOGO_GUI_RENDERER=gpu|cpu` overrides the choice, and the about route shows which
   renderer is in use.
5. The pipeline cache is a file under the cache dir, keyed per adapter. *Measured:* it took
   a cold start on the NVIDIA GPU from 323 to 196 ms.
6. **Who owns the surface.** The shell hands the window's handles (`WindowTarget`, through
   `raw-window-handle`) to the application's `ShellApp::gpu`, and the GPU renderer
   (`gogo_render_gpu::GpuWindow`) creates and owns its wgpu surface. The shell never
   depends on wgpu (§2.1 rule 4; CI checks it). The CPU renderer draws into a pixel
   buffer (`PixelRenderer`), which the shell presents through softbuffer.
7. **A failure later.** A GPU renderer that fails on a frame is made again once. If that
   fails too, the run carries on with the CPU; with `gpu` forced it ends with an error.

wgpu's GL backend needs a loadable `libEGL.so.1` on the library path.
- *Measured:* with it, vello_gpu ran on an integrated AMD GPU through Mesa's EGL (Instrument at 8 ms
  @1×, 22 ms @2×).
- Through NVIDIA's EGL vendor library, device creation fails with "Parent device is lost".
  This is tracked as research in #520's sub-issues.

## 5. Platforms

- **Main thread.** winit owns it, which macOS requires. Input, layout, scene building and
  rendering run there. gogo-core runs on a tokio runtime on other threads (design 25 §1).
- **Linux.**
  - winit dlopens wayland, libxkbcommon and the X11 libraries.
  - wgpu dlopens vulkan-loader and libEGL.
  - The dev shell puts them on `LD_LIBRARY_PATH`. The nix package adds them to the
    binary's RUNPATH instead, so nothing the GUI starts inherits them.
  - IME works through winit; X11 IME has open upstream bugs.
- **macOS.**
  - Metal through wgpu, AppKit through winit, VoiceOver through accesskit_macos.
  - Nothing GUI-specific is in the dev shell beyond the SDK.
  - Builds must stay warning-free (CI denies warnings, and §7 adds clippy on macOS).
- **Never on the host display.** Once they exist, agents run the GUI only:
  - headlessly, with `gogo-gui --render-png` (no window), or
  - inside the headless compositor of `scripts/gui-headless.sh` (Linux): sway in a
    sandbox with no host display, network or home folder, software rendering (lavapipe for
    the GPU path), screenshots under `target/gui-headless/`, or
  - in the Tart VM (`scripts/vm-test.sh`, macOS, needs an `.app`; PR G8).

  Real Metal, HiDPI, VoiceOver, IME and clipboard are a host pass by @noosxe, with the
  steps written into the PR (as in AGENTS.md).

  The headless runner's scenarios find controls by role and accessible name, not by
  position. A `fixture` build run with `--fixture` and `GOGO_GUI_TARGETS=<file>` writes
  each presented frame's controls there: layer, role, name, box in window logical px and
  state flags, never a value. They come from the same AccessKit tree a screen reader gets.
  The real package carries none of it, which its install check asserts.

  The same build also has `--fixture-state STATE`, which shows the fictional data in a
  state the plain fixture never reaches. Each state opens on its own route:
  - `empty`: the library, queue, updates and saves are empty.
  - `signed-out`: the sign-in page.
  - `loading`: no source ever arrives, so the app's Loading panel stays up.
  - `error`: the library and game sources fail with the engine's own error wording.
  - `long`: texts of 60+ characters, many rows, and the failed download near the top.
  It takes `--fixture` or `--render-png`. `--render-png` draws only the skin, so it refuses
  `loading` and `error`. `--fixture-games` sizes only `long`.

  `scripts/gui-headless.sh tour` is the aid for a visual review: on each built-in skin,
  in light and dark, it opens every state that a plain start doesn't show (menus, the
  palette, plan cards, confirmations, prompts, dropdowns, the env table, the cloud-save
  dialogs, hover, focus, pressed and disabled controls, every game tab, the Library's
  grid and list) and starts each fixture state once, with a screenshot of each under
  `target/gui-headless/`. It confirms nothing: a confirmation is cancelled and a hold is
  let go early. It isn't part of `ci`.

## 6. Performance budgets (measured)

| Measure | vello_gpu (discrete NVIDIA GPU) | vello_gpu (lavapipe) | vello_cpu | compute vello (old path) |
|---|---|---|---|---|
| Instrument frame @2×, all effects | 7.4 ms | 61 ms | 70–71 ms | 15.8 ms (NVIDIA) / 241 ms (lavapipe) |
| First frame after process start | ~190 ms | ~130–200 ms | — | ~220 ms |

- The budget is 33 ms per frame for animation and 100 ms for a progress update.
- The GPU path meets both. vello_cpu meets the progress budget.
- On lavapipe, compute vello couldn't keep up with 10 updates/s. Updates queued for seconds
  because nothing coalesced them, which is why sources keep only the newest value
  (design 25 §3).
- About 3 ms of each update was re-parsing skin templates, so templates are parsed at load
  (design 27 §9).

## 7. Build and CI

- **Dev shell (Linux):** wayland, libxkbcommon, vulkan-loader, libglvnd, fontconfig and
  the X11 client libraries (libX11, libxcb, libXcursor, libXi, libXrandr), on
  `LD_LIBRARY_PATH`. `WAYLAND_DISPLAY` and `DISPLAY` stay set, because the shell is used
  interactively; scripts that run the GUI clear them.
- **`nix/app.nix` must change in PR B1.** Today it sets no `cargoBuildFlags`, so it builds
  the whole workspace, and GUI crates would land in the CLI package. PR B1 restricts it to
  `-p gogo-cli` (and its tests to the CLI and core), so the CLI closure doesn't change.
- **GUI packages** (`nix/gui.nix`, #552, Linux only; aarch64 untested):
  - `gogo-gui` builds without `fixture`. Its check phase runs the binary's CLI tests,
    which turn `fixture` on for their own build and compare `--render-png` with the
    goldens. Its install check runs `--version` and `--check-skin` on the installed
    binary, and checks that `--render-png` is refused and that the RUNPATH is complete.
  - `gogo-gui` also installs a desktop entry and an original icon (#717), from
    `crates/gogo-gui/assets/linux/`: `share/applications/gogo-gui.desktop`, and under
    `share/icons/hicolor` the SVG and PNGs from 16 to 256 px that librsvg renders at
    build time. The entry, the icon, the Wayland app id and the X11 class are all named
    `gogo-gui`, which is how a desktop shows the window under its launcher entry; a unit
    test holds them together. The install check runs `desktop-file-validate`. The app
    also sets the window icon itself, from a bundled 64 px PNG made from the SVG
    (`assets/linux/README.md`); only X11 and Windows use it, Wayland takes the entry's icon
    and macOS the bundle's, so the call is not made on macOS. There is no AppStream
    metainfo yet.
  - `gogo-gui-fixture` is the same built with `fixture`; its command `gogo-gui-fixture`
    always passes `--fixture`. `nix run .#gogo-gui-fixture` gives a host pass a window on
    fictional data. Its install check draws a golden with the installed binary. It is
    not in the overlay, and installs no desktop entry or icon.
  - Both are built on one shared dependency build (crane, `cargoArtifacts`): `fixture`
    changes only workspace crates.
  - CI's `gui-package` job builds both when the packaging files (the desktop entry and
    icon among them), the flake, the lockfiles or the workflows change, and in every run
    of everything. Each package has its own runner.
- **CI:**
  - A `gui` path filter covers the GUI crates, `gogo-core` (core changes must still build
    the GUI) and the force files.
  - The existing `test` and `clippy` jobs exclude the GUI crates
    (`--workspace --exclude …`).
  - A new `gui` job runs nextest and clippy `-D warnings` for the GUI crates on ubuntu and
    macOS. Today clippy runs on ubuntu only.
  - `cargo-deny` stays workspace-wide: it compiles nothing, and every dependency's licence
    and advisories must be checked.
  - A `gui-lavapipe` job runs the vello_gpu tests on ubuntu in the nix shell
    (`.#lavapipe`: the dev shell with Mesa's software Vulkan as the only Vulkan driver). It
    runs for the same changes as `gui`, and for the shell's own files.
  - A `gui-headless` job runs `scripts/gui-headless.sh ci`: the script's self-test, then
    `gogo-gui` in the headless compositor: hot reload on the GPU path (lavapipe) and the
    CPU path, the pointer and keyboard check, the idle check on both paths (it fails if a
    frame is presented while nothing changes), the dev mode inspector on both paths (open,
    pick a node, close, reload; design 25 §8), skin import, the built-in skins, big screen at output scales 1
    and 2 and in the smallest window, dark and light mode, and the fallback without a
    Vulkan driver. The pointer and keyboard check, the cloud-save dialogs, the account
    menu, the env table, big screen and the modes also run on the Instrument and Slab
    skins (`--skin`); the checks that edit, import or choose a skin and the idle count stay
    on the Default skin. The list lives in the script, split into three shards that run
    side by side, so a new check doesn't edit the workflow. Its cargo cache is saved on `main`
    only. It runs for the same changes as `gui-lavapipe`, and for the script, its tools
    and the helpers it borrows from the e2e harness.
  - All of it is wired into `CI result` (`ci-jobs.yml` names the three places).
  - The same job checks the dependency rules in §2.1 with `scripts/gui-deps-check.py`
    (`cargo metadata`, direct edges only), whose own tests run first.
- **Cost:** wgpu, naga, the shader tooling, winit and the font stack are the heaviest
  compile in the workspace. *Measured* with the scaffolding (PR B1, skeletons only, no
  external GUI crate yet), the `gui` job took 1 min 57 s on ubuntu without a cache, 44 s
  with one, and 3 min 11 s on macOS without a cache. Most of that is building gogo-core.
  With the two renderers (vello and wgpu, PRs C4 and C5) the `gui` job took 2 min 52 s on
  ubuntu and 4 min 9 s on macOS with a partial cache, and `gui-lavapipe` 2 min 8 s without a
  cargo cache. With winit, the shell and `gogo-gui` (PRs E3 and E4) the `gui` job took
  5 min 25 s on ubuntu and 5 min 28 s on macOS, `gui-lavapipe` 2 min 25 s, and
  `gui-headless` (no cargo cache, with the headless runs) 4 min 38 s.

## 8. Port order

As a PR stack, docs first. Each PR is green on its own, and each item is a sub-issue of
#520.

| Stack | PRs ("PR B1" etc.; these ids name PRs, not decisions) |
|---|---|
| A docs | PR A1 this doc + 25 + updates to 01/03/07/08/09; A2 designs 26, 27, 28 |
| B format | B1 scaffolding (crates, dev shell, deny, CI, `app.nix`); B2 contract; B3 loader, validator, expressions; B4 IR + binding; B5 Default skin |
| C engine | C1 text; C2 layout; C3 scene + `Renderer`; C4 vello_cpu + goldens; C5 vello_gpu |
| D app | D1 model + safety flow; D2 per-job cancellation in gogo-core |
| E shell | E1 interaction; E2 AccessKit; E3 winit shell + headless script; E4 `gogo-gui` on fixture data |
| F real data | F1 library and game; F2 sign-in; F3 plans, confirm, downloads; F4 install flows |
| G v1 features | text input, scrolling, popups, damage tracking, dev inspector, zip import, more built-in skins, macOS `.app`, nix package, big screen and reduced motion |

Code ported from the prototype is brought to this repo's standards as it lands:
- thiserror errors, with miette diagnostics for skin loading;
- no `unwrap` outside tests;
- module docs that cite these design docs;
- a test per rule.

## 9. Open items

Each open item is a sub-issue of #520:

- progress coalescing (design 25 §3);
- template pre-parse;
- the pipeline cache file;
- a byte budget for the cover texture cache;
- GL on NVIDIA's EGL;
- caching the backdrop texture across backdrops;
- glyph hinting for small text at @1×;
- winit 0.31;
- vello_cpu multithreading.
