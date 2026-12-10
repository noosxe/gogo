# 05 — Configuration

Layering is explicit and hand-rolled (no figment/config crate): three merge steps over one
serde struct, fully unit-testable.

## 1. Precedence

```
built-in defaults  <  config file (TOML)  <  environment (GOGO_*)  <  CLI flags
```

Merge is **per key**: a layer only overrides keys it explicitly sets. Unknown keys in the TOML
file → warning (stderr), ignored — never a hard error (forward compatibility).

## 2. File location

`--config PATH` / `GOGO_CONFIG` wins; else `<config_dir>/gogo/config.toml`. Base dirs follow the
platform standard (normative table in 06 §1): XDG base dirs on Linux (`$XDG_CONFIG_HOME` →
`~/.config`), `~/Library/Application Support` on macOS. `GOGO_HOME` collapses config/state/cache
into one flat dir (06 §1). An empty `GOGO_CONFIG` or `GOGO_HOME` counts as unset. A missing file
is not an error (`gogo config path` prints where it would be; `gogo config edit` creates it).

## 3. Schema (defaults shown)

```toml
[download]
dir = "<download_dir>/gogo"   # dirs::download_dir(); fallback ~/Downloads/gogo → ~/gogo
workers = 3                   # parallel chunk connections per file (1..=16)
parallel_files = 1            # simultaneous files (1..=4)
limit = 0                     # bytes/sec; 0 = unlimited (see grammar below)

[library]
# dir = "<path>"              # where `linux-app` and `mac-app` put new games:
#                             # <path>/<gogid>/. Unset: <data_root>/games/, as ever
#                             # (design 18 §6.1). Moves new games only, nothing else.

[auth]
token_store = "keyring"       # "keyring" | "file" — where tokens live; no silent fallback (02 §3, review A6)
# client_id / client_secret: optional overrides of the Galaxy public client — public
# values, not secrets (review C3); unset = built-in defaults (02 §1)

[gog]
language = "en"               # preferred installer language (fallback chain: 04 §1)
platform = "current"          # "current" | "windows" | "mac" | "linux" | "all"
locale = "en-US"              # products API locale (localized titles)

[network]
timeout_secs = 30             # per-request timeout (API JSON calls)
idle_timeout_secs = 30        # no-progress window on CDN streams
retries = 5                   # max attempts per retryable request (07 §3)
api_parallel = 4              # concurrent catalog/downlink/checksum fetches

[state]
catalog_ttl_hours = 24        # catalog cache freshness (06 §3)

[mac_app]
# d3dmetal = "yes" | "no"     # consent to fetch D3DMetal under Apple's Game Porting
#                             # Toolkit licence (#71, design 16 §3). Unset: `gogo mac-app`
#                             # asks once on a terminal and writes the answer here;
#                             # headless builds fall back without it.

[linux]
# umu = "zipapp" | "system"   # how gogo runs umu-launcher (design 18 §2.1). Unset: the
#                             # first `gogo linux-app` build asks (zipapp download) and
#                             # writes the answer here; headless builds fail naming the key.
# proton_dir = "store" | "steam" | "steam-flatpak"   # where new GE-Proton builds go:
#                             # gogo's store, or a Steam's compatibilitytools.d (`steam`: the
#                             # native one, else the only one; `steam-flatpak`: Flatpak's).
#                             # Asked once on a terminal when a Steam exists; headless and
#                             # unset: the store, with a note. New installs only (18 §2.2)
# galaxy_default = "off" | "on" | "ask"   # Comet beside a game that has no `galaxy` setting of its
#                             # own and ships the Galaxy SDK (or that compat data recommends it
#                             # for): `on` turns it on, `ask` asks once per game on a terminal
#                             # (headless: off, with a hint), `off` (unset) leaves it off (23 §1.3)
# default_runtime = "ge-proton[/<ver>]" | "path:<dir>"   # the Proton build games use unless
#                             # --runtime says otherwise; unset: the catalog's GE-Proton (18 §1)

[snapshots]
auto = true                   # a new `linux-app` game on btrfs gets a subvolume game dir,
#                             # its `initial` snapshot after setup, and autosnapshot on
#                             # (design 20 §2.1, §7.1). false: as `--no-snapshots` on
#                             # every build (a plain dir, autosnapshot off). Games built
#                             # already keep their own setting (`snapshot <gogid> auto`).
keep_auto = 5                 # automatic snapshots kept per game, newest first (20 §7.2);
#                             # `initial` and manual ones are never pruned

[cloud_saves]
keep_backups = 20             # backup dirs kept per game under cloud-saves/backups/<gogid>/,
#                             # newest first (22 §7.1, D7); 0 counts as 1

[gameplay]
read_playtime = true          # show GOG's playtime of a game: its page asks GOG for it
#                             # (docs/24-gog-playtime.md §8.1); false: never asked, not shown
report_sessions = false       # report the play sessions the Linux launchers record to GOG
#                             # (docs/24 §8.3, opt-in). The setting at a game's start
#                             # decides: the launcher stamps it on the session, and a
#                             # session started while it was off is never sent (D2). The
#                             # first read of the sessions with it on (the GUI's start, a
#                             # game's exit, a CLI command that loads the account) also
#                             # marks where each game's file ends: nothing before is sent
#                             # The launchers read it from GOGO_CONFIG or the default path,
#                             # never from a command's --config
```

### Rate value grammar (`--limit`, `download.limit`)

```
<number>[.<number>]<unit>[/s]      unit ∈ B | KiB | MiB | GiB (binary, case-insensitive)
```

Examples: `--limit 4MiB/s`, `--limit 500kib`, `--limit 10485760`. Bare numbers are bytes/sec.
Rejected: sub-32 KiB/s values (pointless, invites stalls) with a clear usage error (exit 2).
Internally: `u64` bytes/sec. At the floor the limiter splits read buffers so a single ask
never exceeds burst capacity (04 §4, review A4).

## 4. Env overlay

Rule: **flattened** `GOGO_<NAME>` (one prefix, no mechanical section join — review C2; this
table is normative). Same parse rules as TOML values:

| Env | Key |
|---|---|
| `GOGO_DOWNLOAD_DIR` | `download.dir` |
| `GOGO_LIBRARY_DIR` | `library.dir` (empty: unset) |
| `GOGO_WORKERS` | `download.workers` |
| `GOGO_LIMIT` | `download.limit` |
| `GOGO_PARALLEL_FILES` | `download.parallel_files` |
| `GOGO_TOKEN_STORE` | `auth.token_store` |
| `GOGO_LANGUAGE` / `GOGO_PLATFORM` / `GOGO_LOCALE` | `gog.*` |
| `GOGO_RETRIES` | `network.retries` |
| `GOGO_CONFIG` | config file path (meta, see §2) |
| `GOGO_HOME` | base-dir override: config/state/cache collapse into `$GOGO_HOME` (06 §1) |

Env values are only applied when the variable is set and parses; a bad value → exit 2 with the
offending name (env mistakes should be loud, not silently ignored).

## 5. CLI overlay

`cli.rs` holds `Option<T>` mirrors of override-able keys (`--dir`, `--workers`,
`--parallel-files`, `--limit`, `--language`, `--os` → overlays `gog.platform`, `--retries`);
`Some(_)` wins over every other layer. This is the whole merge surface — no hidden
interactions. `--library` on a `linux-app` or `mac-app` build is `library.dir`'s (not on
`--retarget` or `--portable`: neither places a game). `--no-snapshots` on a `linux-app`
build turns `snapshots.auto` off for that build.

## 6. Validation & path handling

- Range checks after merge: `workers 1..=16`, `parallel_files 1..=4`, `retries 0..=20`,
  `api_parallel 1..=16`, rate grammar above. Violations → exit 2 naming the key and layer.
- `~` expansion + `dirs` resolution on `download.dir` at load time; the resolved absolute path
  is what the engine sees (`gogo config get download.dir` shows the resolved value).
- `library.dir` gets the same expansion but stays unset when nothing sets it: unset is not a
  path, it means today's `games/` (`gogo config get library.dir` shows that dir). It is
  checked when a build is about to use it (`macapp::launch::Library::resolve`, exit 2, before
  any download), because only then does it matter: refused inside `download.dir` or the depot
  cache (their walks and cleanups must not meet a game), anywhere inside the data root (the
  stores, `compat/`, `game-locations/`; `games/sub` would be found by neither `games/<gogid>`
  nor a record), and on anything gogo can't create a file and a
  symlink in (a Proton or Wine prefix needs both). Symlinks are resolved first, so a link into
  the download dir is the download dir. The check leaves nothing behind: it probes the nearest
  dir that exists and creates the library on the first build. A `..` is resolved first, or
  refused when it goes through a dir that doesn't exist. On Linux the plan then refuses `/tmp`,
  as it does for any game's dir, for umu's private `/tmp` (design 18 §2.3). Naming `games/` itself is the same as unset.
- Secret-bearing keys do not exist in config (tokens live in the TokenStore, 02 §3) — the file
  is safe to commit/share.

## 7. Precedence example

`download.dir` resolution order: CLI `--dir /tmp/x` → env `GOGO_DOWNLOAD_DIR` → TOML
`[download] dir = "…"` → default `<Downloads>/gogo`. Each layer present wins only over lower
layers, per key; e.g. env sets `GOGO_WORKERS=8` while CLI passes `--limit 1MiB/s` → workers 8,
limit 1 MiB/s.

`library.dir` resolves the same way: `--library` → `GOGO_LIBRARY_DIR` → `[library] dir` →
unset (`<data_root>/games/`). It takes effect for a game's first build only (design 18 §6.1).
