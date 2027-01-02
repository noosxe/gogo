# 03 — CLI

`gogo` — a single binary. Global flags apply to all subcommands. Automation rules: **results
on stdout, human progress on stderr, stable exit codes, no prompts unless unavoidable.**

## 1. Commands

### `gogo login`
Interactive browser paste-code flow (02 §2).
`--code <code>` non-interactive · `--print-url` only print URL · `--force` re-login over
existing session.

### `gogo logout`
Delete stored tokens. `--all-stores` clear keyring + file · `--purge-state` also remove
state.json + catalog cache + verify-cache (06 §3), the user name kept for Comet and the
desktop app's cover pictures (02 §3). Every store asked for is tried, even after one
fails; the first failure is the error. A `--purge-state` that could not delete something
says which things (by name, never a path), still deletes the rest, and ends with exit 1
(local I/O failure); the sign-in is gone by then.

### `gogo whoami`
Username, user id, country, wallet balance, counts. `--json`.

### `gogo list`
Owned games table: `ID  TITLE  OS  INSTALLERS  SIZE  LOCAL`. `LOCAL` is what is set up on
this machine, read from disk (no network): the built app leads, `linux depot 2.31 en-US +2 DLC`
(platform, lane, then version, language and DLC count when known; a depot build has no
version string on disk, so usually `linux depot en-US +2 DLC`). Build ids are never shown
(they stay in `--json`). A depot cache for the built build is implied and not shown; one for
another build follows as `+ cache (other build)`; a downloaded installer as
`+ installer <version>`. With no app: `cache <lang>` (or `cache`), or
`✓ installer <version>`; `–` when nothing is local.
`--installed` lists only games with any of these. `--json` adds `installed` and `local`
(`built`: platform, lane, version, build_id, dlc_count; `cache`: build_id, language;
`installer`: version) to each game.
Sorted by title. Sources: library list (`getFilteredProducts` `mediaType=1`, always live,
paged — **games only**) + catalog cache (sizes, versions). DLCs are part of their game:
indented rows via `--with-dlcs`, never library entries. `--refresh` also busts the product
cache.
`--search <text>` title substring · `--os <windows|mac|linux|all>` filter · `--with-dlcs` include
DLC rows (indented) · `--refresh` bypass catalog cache · `--json`.

`--json` shape:
```json
[{ "id": 1075439258, "title": "Hot Brass", "slug": "hot_brass",
   "os": ["windows", "mac", "linux"], "installers": 3,
   "total_size": 724243232, "installed_version": "2.2.2" }]
```

### `gogo info <game>`
Full catalog entry: base facts (title, developer, platforms, release date), every download
entry (kind, os, language, version, size, files count), DLC tree, extras list with sizes.
`--json` dumps the raw product JSON (as stored in cache, minus nothing — it has no secrets).

### `gogo download <game>… | --all`
The main event. Selector `--all` means every game in the library list (games only; DLCs
enter exclusively via `--with-dlcs` from their parent game) with `--yes` or a confirmation
prompt listing totals.

Hidden games are excluded: the default `getFilteredProducts` query returns only visible
products (live-checked 2026-10-09 — six candidate surfacing params were all no-ops), so
the listing matches the GOG web default view. Surfacing them is v2 (09 §3).

Content selection flags (all combinable):

| Flag | Default | Meaning |
|---|---|---|
| `--os <os>` | host OS, else `windows` ↓ | `windows`/`mac`/`linux`/`all` |
| `--language <code>` | `en`, else first available | installer language (`en`, `de`, `fr`, …) |
| `--dlc <id\|title>` (repeatable), `--all-dlcs` | off | include owned DLC installers, by id or title / all of them (`--with-dlcs` is a hidden alias of `--all-dlcs`; design 19) |
| `--include <kinds>` | off | repeatable: `patches`, `extras`, `lang-packs` |
| `--only <kinds>` | off | exclusive selection, replaces default (installers) |

↓ Default `--os` = host OS (`linux` on Linux, `mac` on macOS); a game with no host-OS
installers falls back to its `windows` entries with a printed notice (GOG ships few Linux
builds — the same reason lgogdownloader defaults to linux+windows). Windows installers on
Linux are a first-class use case, not a corner case: Lutris/Bottles/Steam (Wine/Proton)
consume exactly these files. gogo stores them and stops there — executing installers is the
user's layer and stays a non-goal for the tool itself.

Behavior flags:

| Flag | Default | Meaning |
|---|---|---|
| `--dir <path>` | `download.dir` | destination root for this run |
| `--dry-run` | off | print the plan (files, sizes, destinations), touch nothing |
| `--force` | off | redownload even if a matching verified file exists |
| `--yes` / `-y` | off | skip confirmation prompts |
| `--limit <rate>` | `download.limit` | per-run rate override (05 §3 grammar) |
| `--workers <n>` | `download.workers` | per-run parallelism override |
| `--parallel-files <n>` | `download.parallel_files` | simultaneous files (1..=4) |
| `--no-disk-check` | off | skip free-space preflight |

Game selectors accept **id**, **slug**, or case-insensitive title substring. Ambiguous →
interactive pick (dialoguer) or, non-TTY, exit 2 with the candidate list. Unknown → exit 2.
A DLC id/slug as a selector resolves to its **parent game** (with a notice); DLC content
itself is selected via `--with-dlcs` (A1). *(Amended, design 19 §2: `--dlc <id|title>` and
`--all-dlcs` select owned DLC by id or title; a DLC id as the game selector still resolves
to its parent.)*

Exit summary (human): per-file lines `✓ name (size, elapsed)` / `↷ skipped (already present)` /
`! failed (reason)` + totals. `--json` adds a machine summary with the same facts.

### `gogo update [<game>…] | --all`
Detect outdated installers (06 §4: catalog `version` vs record; `--strict` additionally
compares checksum-XML build id + timestamp) and run the download pipeline for exactly those
files. What was downloaded decides, not the host or the config: a Windows installer is
updated on a Mac and on Linux too, each OS and language by its own record (#1222). An
installer is updated whole, with the parts a new version added (#1273), and which one was
downloaded last stays as it was, because a build takes that one. DLC installers and extras
aren't updated. A named game with no downloaded installer is said to have nothing to update.
Each catalog entry it fetches is kept in the catalog cache, unless the one there is newer or
says more, so `gogo apps show` can compare with it (#1268).

`--all` skips an installer with a newer version when none of its files is in the download
folder, with a line per game that names `gogo update <id>`, which downloads the newer one
there. That isn't a failure. Besides a deleted installer, this is one saved elsewhere with
`gogo download --dir`, or before `download.dir` changed: where a download went isn't
recorded, so the line doesn't say which. When gogo can't tell whether the files are there
(an unreadable folder, a link to a disk that isn't connected) it skips the game too and says
so. A download folder that is missing, empty or unreadable stops `--all` with exit 1 before
anything is downloaded.

With no args it asks for a game or `--all` and exits 2; an interactive picker of outdated
games isn't built yet.

### `gogo verify [<game>…] | --all | --path <file>… | --rebuild`
Recompute per-chunk MD5 of downloaded files against their checksum docs (cached in state;
re-resolved if missing). Read-only, no rate limit. Prints ok/corrupt per file; exit 5 if any
corrupt. `--fix` re-downloads corrupt files (aliases into the download pipeline).

`--rebuild` walks the download dir and adopts verified files into records (fresh state or a
new machine with copied files — 06 §5).
`--rebuild --reset-records` first moves a state.json that can't be read aside as
`state.json.bad-<time>` (06 §2a); a readable one is left. Exit 1 also means the files arrived
but their records could not be saved (06 §2a).

### `gogo config <subcommand>`
`path` — print the config file location (creating nothing).
`get <key>` / `set <key> <value>` — read/write the TOML file (set creates dirs, keeps
comments preserved via a `toml_edit` round-trip — decided, review D7).
`edit` — open `$EDITOR`.

### `gogo completions <shell>`
Print the completion script to stdout — `bash` · `zsh` · `fish` (clap_complete; also
`elvish` · `powershell`). Pure output: no config read, no session, nothing on stderr, so
the script pipes cleanly into an install. Install paths (bash): file-based
(`gogo completions bash > ~/.local/share/bash-completion/completions/gogo`) or
`eval "$(gogo completions bash)"` in `~/.bashrc`; zsh: dump to a `fpath` dir as `_gogo`
(`compinit` picks it up); fish: `gogo completions fish > ~/.config/fish/completions/gogo.fish`.
Known quirk: macOS system bash 3.2 can garble `source <(gogo completions bash)` FIFO
sourcing for any multi-write producer — use the file or eval path there.

### `gogo mac-app <GAME|installer-path>`
> **Amended 2026-10-23 (#73):** a game selector builds from the game's depot tree
> (design 15), falling back to its downloaded installer when it has no depot build;
> an installer path keeps the lane below. Lane rules: design 15 §1.

Convert a downloaded Windows offline installer into a self-contained macOS
`.app` (double-click launch, drag to Applications). Silent Inno Setup install
into a bundled WINEPREFIX; Wine runtime resolved per design 10 §3 + design 12
(`auto` / `brew` / `gptk` / `path` / catalog ids `staging`·`devel`·`stable` with
download + cache), copied into the bundle; ad-hoc codesigned. macOS only (exit 2
elsewhere). Full specs: **design 10**, **design 12**; discovery: docs/13, docs/15.
Exit 7 on conversion failures. Names/flags: `--name`, `--library` (where the game's files and
prefix go: design 18 §6.1; not with `--portable`), `--runtime`,
`--runtime-version`, `--runtime-path`, `--out`, `--recipe`, `--interactive` (#76: recipe and runtime menus are opt-in), `--json-progress`,
`--json`, `--yes`. Per-game fixes
(registry tweaks, extra installer flags, entry-point override) come from
community recipes — design 11.

### `gogo linux-app <GAME|installer-path>`

The Linux sibling of `mac-app` (Linux only): a Windows game set up to run through GE-Proton
and umu, as `games/<gogid>/` plus a menu entry. `--library <path>` (`library.dir`,
`GOGO_LIBRARY_DIR`; design 05, design 18 §6.1) puts a new game in `<path>/<gogid>/` instead,
as it does on `mac-app`. Full spec: **design 18** §10. Per-game
subcommands take a GOGID: `setup`, `compat`, `doctor`, `next-renderer`, and (#234, design 18
§7.6):

- `env list <gogid> [--reveal] [--json]`: every env var the game gets at its next launch,
  with its source and what it beats; values of secret-looking names hidden.
- `env list <gogid> --all [--reveal] [--json]` (#233, design 18 §7.7): every switch this game's
  Proton build has, by component, one line each: what it does, its default, whether it applies
  to this game's renderer and GPU (`yes`, `no` and why, `?`), where gogo knows it from, and
  what sets it now. Nothing is left out for not applying. Reads the build's files; no network.
- `env describe <gogid> <NAME> [--reveal] [--json]`: one switch in full (an env var, a
  `VKD3D_CONFIG` flag or a `dxvk.conf` key, any case), with how to set it. Exit 1 for a name
  gogo doesn't know, offering similar ones.
- `env set <gogid> KEY=VALUE…` / `env unset <gogid> KEY…`: the user's own, in the game's
  override file. A key gogo owns is refused with exit 2 and nothing written.
- `args <gogid> [-- <args…> | --clear] [--json]`: show, set (after the game's own args) or
  clear the user's launch args.
- `wrapper <gogid> [-- <words…> | --clear] [--json]` (#271, design 18 §7.8): show, set or clear
  the command the game runs under (`-- gamescope -f --`, `-- gamemoderun`), one word per
  argument and no shell. It runs outside umu-run; the game's env applies inside it. A shell
  string, a relative path or `%command%` is refused with exit 2 and nothing written. `env list`
  shows it too, and `doctor` warns when its program isn't on `PATH`.
- `display <gogid> [wayland|x11] [--hdr auto|on|force|off] [--monitor <output> | --no-monitor]
  [--clear] [--json]` (#292, #295, design 18
  §7.9): show, set or clear which of Wine's display drivers the game gets. `wayland` is Wine's
  Wayland driver when the launch finds a Wayland socket, else X11 and a log line saying why;
  `x11` keeps a session-wide `PROTON_ENABLE_WAYLAND` away from the game. `--hdr` maps onto
  GE-Proton's HDR switches in Wayland mode. `--monitor DP-1` names the output Wine's Wayland driver
  treats as primary, i.e. the monitor the game opens on (`PROTON_WAYLAND_MONITOR`; Wine can't move a
  window between outputs itself); `--no-monitor` drops only that, `--clear` all three. `env list`
  and `doctor` show it.

- `move <gogid> <dir> | --default [--dry-run] [--json]` (#278, design 18 §6.1): move a built game
  to `<dir>/<gogid>/` or back to `games/`, keeping its prefix and saves. A rename on one
  filesystem; across filesystems, a copy compared byte for byte before the original goes. Stopped
  at any point, the game runs from where it was, and the next move cleans up. Refusals (it's
  running, the target holds that name, a recorded drive isn't mounted, not enough room) exit 7
  and touch nothing; a `<dir>` gogo won't use as a library exits 2. Linux only so far.
  `move <gogid> --adopt <dir> [--dry-run] [--json]` (#283) moves nothing: the game's own dir (the one
  named `<gogid>`; its parent is checked as a library, and `games/<gogid>` drops the record) is
  already where you say, because a drive mounts at a new path or the dir was moved by hand. gogo
  checks `gogo-launch.toml` is there and is this game's, then points the record, `launch.conf` and
  the menu entry at it. Refused (exit 7, nothing touched) while the recorded dir (or `games/<gogid>`)
  still exists, naming both paths, while the game runs, or while a lock is held; an interrupted move
  is settled first.

- `snapshot <gogid> list|create|rollback|delete|auto` (#365, design 20 §8): snapshots of the built game
  on btrfs (ZFS later); `--no-snapshots` on a build or a change skips its snapshot. `list
  [--no-space]`, `create [--label]`, `delete <n>…` and `auto [on|off]` take `--json`; the
  changes take `--yes` and `--dry-run`. Refusals (the game runs, a DLC add or a move isn't
  finished, its drive isn't there, no snapshots on its filesystem) exit 7 and touch nothing.
  `rollback` comes with #404.

Verb-first `env list|set|unset`, as `config get|set` and `runtimes list|install`. Edits
print `key old -> new` lines on stdout and warnings on stderr, and apply at the next launch
(it runs setup on the changed override); nothing is rebuilt.

### `gogo runtimes <list|install|prune>`
Manage the Wine runtime store (design 12 §4): `list` (cached + catalog, `--json`),
`install <id> [--version]` (download → probe → cache), `prune [--all | <id>]`.
Catalog entries are live-probed (docs/15); GPTK installs require explicit consent
(Apple EULA, design 12 D9).

### `gogo recipes <list|show>`
Inspect the Lutris corpus without converting anything (design 11 §1).
`list <installer-path>` (or `--name <game>`) searches lutris.net for the
game and prints its ranked `runner: wine` installers (slug, version, author,
updated, wine pin); `show <installer-slug>` live-fetches that script (or
reads a local script JSON file) and prints the execution plan: applied steps
vs skipped-with-reasons, harvested setup flags, the launch override, and the
wine pin's runtime recommendation (design 12 §7). `--json` on both; a hidden
`--lutris-base` exists for tests/mirrors. gogo consumes Lutris scripts — it
hosts no recipes of its own. Full spec: **design 11**.

### `gogo __pe-scan <DIR> [--exe EXE] [--json]` (hidden, debug)
PE import scan of a game tree (#63, docs/19 §6.2): main exe and its bitness,
detected engine, graphics API classification, helper DLLs (`d3dcompiler_*`,
`d3dx*`, `xinput*`, `xact*`) and runtime-loaded DLL names. Read-only; the
input for L1 renderer selection (design 16).


## 2. Global flags

| Flag | Env | Meaning |
|---|---|---|
| `-C, --config <path>` | `GOGO_CONFIG` | config file location (05 §2) |
| `-v / -vv` | — | debug / trace logging (stderr) |
| `--log-file <path>` | — | full-trace log to file: scrubbed, `0600`, appended (07 §4) |
| `--json` | — | machine output for results (stdout) |
| `--json-progress` | — | NDJSON progress events on stdout (implies `--json`) |
| `--no-progress` | — | no indicatif bars (auto when !stderr.is_terminal) |
| `--quiet` | — | errors only |
| `--color <when>` | — | auto/always/never |

## 3. Interaction rules

- Never prompt when stdin/stdout is not a TTY (except `login`, which is inherently
  interactive and says so).
- `download --all` without `--yes` shows the plan table + total size and asks for
  confirmation (TTY). Non-TTY without `--yes`: print the plan and abort, exit 2 — a bulk
  run never starts silently (review B1).
- Disk full, checksum mismatch, auth failure: fail fast with a specific exit code; other files
  in the batch continue (failures collected, summary at the end).

## 4. Output streams

| Stream | Contents |
|---|---|
| stdout | tables (list/info), `--json` results, `--json-progress` NDJSON |
| stderr | progress bars, warnings, log output, prompts |

`--json-progress` emits one JSON line per event, flushed per line. The shape depends on
the lane:

- **Offline installers, mac-app, linux-app, DLC, updates, saves:** `ProgressEvent`
  (`engine/events.rs`), externally tagged (e.g. `{"ChunkDone":{…}}`); unit variants
  (`PrefixStaged`, `InstallStarted`, …) are bare JSON strings. Events for which
  `is_live_only()` is true (`WorkStarted`, `WorkProgress`, `WorkDone`) only drive the live
  status line and are not printed.
- **Depot downloads** (`gogo depot …`, design 14): `DepotEvent` (`gog/depot.rs`),
  internally tagged with camelCase names (e.g. `{"type":"resolved","productId":…}`).

`PlanReady` fires during planning
(so `--dry-run` still yields one event) and `Done` is terminal. This section is the one
place that defines the shape. In-process frontends (the desktop GUI, design 25) consume
the Rust `ProgressEvent` type directly, not this stream.

## 5. Exit codes

| Code | Meaning |
|---|---|
| 0 | success (including "nothing to do") |
| 1 | unexpected/runtime error (bug or I/O) |
| 2 | usage error: unknown game, ambiguous selector, bad flag value |
| 3 | auth: not logged in, login failed/aborted, unauthorized after refresh |
| 4 | network: retries exhausted on API/CDN |
| 5 | verification failure: checksum mismatch (download or `verify`) |
| 6 | disk: insufficient space or unwritable destination |
| 7 | mac-app conversion failure: runtime missing/invalid, installer exit ≠ 0, no entry point, codesign failure, recipe error (design 10 §4, design 11 §5) |
| 130 | interrupted (Ctrl-C), state flushed, resumable |

Batch semantics: if any file fails with code-class X and none with a higher class, exit with
the highest failed class (e.g. one corrupt file → 5 even if others succeeded). Numeric order
is **outcome severity** (auth 3 < network 4 < data-integrity 5 < disk 6 — review C1): a
batch reports the worst thing that happened, so automation always sees it.

## 6. Examples

```
$ gogo login            # browser opens, paste redirect URL back
$ gogo list --search brass
  ID          TITLE     OS                 SIZE     LOCAL
  1075439258  Hot Brass win mac linux      691 MiB  ✓ 2.2.2

$ gogo download Hot Brass --with-dlcs --limit 4MiB/s --dry-run
  plan: 2 files, 1.1 GiB → ~/Downloads/gogo/Hot Brass/
    installer windows en 2.2.2  setup_hot_brass_2.2.2_(85647).exe   691 MiB
    dlc       windows en 1.0    (soundtrack archive, name from server)  212 MiB

$ gogo download 1075439258 -y
  ⠴ setup_hot_brass_2.2.2_(85647).exe  512/691 MiB @ 24 MiB/s  eta 00:12
  ✓ 2 files, 1.1 GiB in 47s

$ gogo update --all --strict
$ gogo verify --all
```
