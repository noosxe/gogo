# 26 — Skin contract (#520)

Status: **accepted** (2026-11-25). **Contract version 1.0 (draft)**: it stays a draft
until the first GUI release, then freezes as 1.0 (§8). The crate is `gogo-contract`
(design 24 §2). This is the reference for skin authors as well as for the code.

This doc is what the app guarantees every skin, and what every skin has to go through. A
skin decides *where* and *how* things are drawn. The app owns:
- *what* is drawn: the data;
- *what happens*: the actions;
- *whether it is safe*: the safety flow.

The format skins are written in is design 27. How the app implements this contract is
design 25.

The contract was mapped from the CLI surface (designs 03, 07, 12, 18–23) as of 2026-11-25.
Every source and action names the CLI command it stands for, so a new CLI feature has an
obvious place to land here. It needs a pass whenever a CLI feature lands.

## 1. Layers

```mermaid
flowchart LR
  core["gogo-core<br/>engine · plans · ProgressEvent"] --> adapter["Contract adapter<br/>sources · actions · routes"]
  adapter --> safety["Safety flow<br/>plan · confirm · prompt · error"]
  adapter --> skin["Skin<br/>layout trees · tokens · assets"]
  safety --> render["Renderer"]
  skin --> render
  skin -. "invokes by name" .-> adapter
```

- **The adapter is the only thing a skin talks to.**
  - It turns engine state into typed, masked, read-only *sources*.
  - It turns named *actions* into engine calls.
- **The safety flow is drawn by the app**, on top of or inside whatever the skin draws.
  Skins can style it; they can't reach behind it.
- **The default skin is written in the same format against the same contract.** It is
  the reference skin, and the test suite loads it through the public loader (S17).

## 2. Types

| Type | Meaning | Helpers a skin may call |
|---|---|---|
| `Text` | display string, already localised | pipe stages `upper`, `lower`, `trim n` (design 27 §7), `fmt.label(x)` → "Runtime install" |
| `Bytes` | u64 | `fmt.bytes(x)` → "18.6 GB", `fmt.rate(x)` → "48.2 MB/s" |
| `Time` | instant | `fmt.date`, `fmt.ago` → "2 days ago" |
| `Duration` | span (seconds) | `fmt.hours` → "41 h", "25 min" under an hour, "1 min" under a minute; `fmt.eta` |
| `Fraction` | 0.0–1.0 | `fmt.pct` → "62%" |
| `Number` | a count or another plain number | compared and negated; there is no arithmetic. `fmt.count(n, one, many)` → "1 file", "2 files" |
| `Bool` | yes or no | `not`, `and`, `or` |
| `GameId` | numeric GOG id | opaque in skins: only passed to actions |
| `JobId` | a job's id | opaque in skins: only passed to actions |
| `Art` | image handles `cover`, `background`, `logo`, plus `colors: [Color]` | used by `art`/`image` elements only; never a URL |
| `Status` | `ready · running · downloading · setting_up · update_available · failed · not_installed · queued · paused` | `status.word(s)`, `status.tone(s)` → a token name |
| `Os` | `windows · mac · linux` | |
| `RichText` | a game's description as paragraphs, with links and HTML removed | shown whole, as text; never parsed by a skin |
| `ActionRef` | an action and its arguments, chosen by the app (a doctor check's fix) | opaque in skins: only tested for null in contract 1.0 |
| `Masked<T>` | a value, or `•••` with `secret: true`; the clear value is never in the binding scope | |
| `List<T>` | ordered; a `list` or `data-table` virtualises it (design 27 §5.4) | `where`, `sort`, `take`, `skip`, `len`, `first` in expressions |
| `Option<T>` | may be null | `?.` and `else` in expressions |

**Identifiers are not words.** A field that holds one of a fixed set of identifiers (a job's
`kind` and `state`, a check's `result`, a snapshot's or a file's `kind`, a saves row's
`action`, an exe's `category`) is shown through `fmt.label(x)`, which gives the app's words
for it ("runtime_install" is "Runtime install"). The table lives in the app, so every skin
says the same; an identifier it has no entry for reads with its underscores as spaces and a
capital first letter, never raw. A skin compares and styles by the identifier itself.

Sizes, times and counts arrive as numbers, never pre-formatted strings. A skin can then
draw an LCD readout, a bar or a sentence from the same field.

## 3. Data sources

**Field types.** A field written without a type is `Text`, and `name?` is `name: Text?`.
`gogo_contract::shapes` holds the same shapes as data; a test keeps the two in step. The
loader checks every field path a skin names against them (S16, design 27 §7).

Columns: **Source** (name and parameters), **Shape**, **Live** (how it updates), **From**
(the CLI command it stands for).

- **Event:** the source updates when the engine reports a change: a job event, a setting
  written, a refresh finished.
- **On demand:** the source is computed when a route asks for it and when its refresh
  action runs. A record-shaped one carries `checked_at: Time?`, null when it never ran.
- **Live** job sources update at most 10 times a second each, and only the newest value is
  kept (design 25 §3).

### 3.1 Account and app

| Source | Shape | Live | From |
|---|---|---|---|
| `account` | `{ signed_in: Bool, username: Text?, avatar: Art? }` | event | `whoami` |
| `app` | `{ version, contract, os: Os, reduced_motion: Bool, high_contrast: Bool, big_screen: Bool, width: Number, height: Number, locale }` | event (OS setting change; `width` and `height` on resize and big screen) | — |
| `ui` | the skin's own declared local state (§6.4) | on write | — |
| `route` | `{ current: shell\|sign-in\|library\|game\|queue\|updates\|saves\|apps\|runtimes\|doctor\|settings\|about }` | event (navigation) | — |

`route.current` is the name of the route on screen (§6.2). A skin tests it to show which
nav button is current: `button … on="{route.current == library}"`. The route's own
parameters are not in the shape: they differ per route and have no one type, and a route reads its own
as `$name` (design 27 §7).

**What `account` and `app` say.**

- `account.avatar` is not provided yet: it is always null, as the app reads no picture of
  the account.
- `app.reduced_motion`, `app.high_contrast` and `app.big_screen` follow the window's
  settings. `reduced_motion` and `high_contrast` start from what the desktop asks: on
  Linux the settings portal's `reduced-motion` and `contrast` (1 asks for more) and
  changes to them reach the sources; elsewhere there is no such preference yet and both
  are false until the user sets one. `high_contrast` has no setting of its own.
- `app.width` and `app.height` are the size of the page being drawn, in whole logical px:
  the window's size less the safe area, at the app's zoom (design 25 §9), never under
  640×400 (a smaller window is laid out at 640×400 and scaled down to fit, to a zoom of
  0.25). They come from the window alone, not from anything the skin lays out, nor from
  the dev mode's inspector, so one window size always gives one value. While a safety
  screen is drawn at 1× in big screen (design 25 §9) they say the size of that page, so a
  skin's layout may change under it. There is no other size here: no scale, physical or
  monitor size, or safe-area inset.
- `app.locale` is the language tag of the session (`de-DE`) from `LC_ALL`, `LC_MESSAGES`
  or `LANG`, `en-US` when none names a language. It is read when the app starts and does
  not follow a change.
- `art.logo` and `art.colors` are not provided yet: the store holds no logo, so the
  handle draws nothing, and `colors` is an empty list. A skin that wants a colour of its
  own for a game takes `art.colors | first` with an `else`.

### 3.2 Library and search

| Source | Shape | Live | From |
|---|---|---|---|
| `library(filter?, sort?)` | `List<GameSummary>`; filter `{ text, os, installed, with_dlc, category }` | event | `list` |
| `library.stats` | `{ count: Number, installed: Number, disk_bytes: Bytes, updates: Number, error: Text? }` | event | `list` |
| `search(query, categories?, os?, owned?)` | `List<SearchHit{ kind: game\|dlc\|pack\|goodie, id: GameId, title, owned: Bool, os: [Os], art: Art }>` | on demand, debounced | `search` |

`library.stats.error` is the title of the library's read failure ("The library could not
be read") while the last read failed, else that of the installed games' read failure
("The installed games could not be read", when the games on this machine can't be told
apart from the others), else null. It is always a title the app fixes,
never the failure's message or any other detail of the error. A skin says so on the
library page and offers `library.refresh`, which reads again and clears it unless the
read fails again. With the library's failure, an empty `library` means the read failed,
not that nothing is owned, so the skin shows that in place of its empty-library text;
with the installed games' failure, the games are listed but none can be told to be
installed.

`GameSummary` = `{ id: GameId, title, art: Art, status: Status, platforms: [Os], runs_via: Text?, size_on_disk:
Bytes?, playtime: Duration?, last_played: Time?, progress: Fraction? (while a job runs),
update: UpdateHint?, update_state: none|download_stopped|half_laid }`. `BuildRef` = `{ version, build_id }`.

`update_state` says an update of the game stopped part way: `download_stopped` while it
downloaded, `half_laid` while it laid its files, else `none`. It is on the summary and not
only on the game page, so a library card and an Updates row replace their "Update" key
with "Continue update" (`game.update`, which plans and asks again) or "Finish update"
(opens the game page, where `game.update_finish` and `game.update_undo` have their own
confirms). The summary has it for a game set up on this machine; every other has `none`.

`playtime` is how long the account played the game, as GOG counts it on every machine
and client; null when it is not known, was never played, or reading it is turned off.
Skins write it as "Played 3 h" (`fmt.hours`) and show nothing while it is null.

`platforms` are the systems a cached catalog entry has installers for, else the ones the
library listing's `worksOn` names; empty when neither says.

### 3.3 One game

| Source | Shape | Live | From |
|---|---|---|---|
| `game(id)` | `GameSummary` + `{ slug, genre, year: Number, developer, publisher, description: RichText, languages: [Text], installed_build: BuildRef?, lane: installer\|depot\|linux_app\|mac_app\|none, running: Bool, dlc_state: none\|add_stopped\|remove_stopped, dlc_abandonable: Bool }` | event | `info`, `apps show` |
| `game.builds(id, os?)` | `List<Build{ version, build_id, date: Time, size: Bytes, generation: 1\|2, legacy: Bool, newest: Bool, this_machine: Bool }>` | on demand | `builds` |
| `game.files(id)` | `List<FileEntry{ kind: installer\|patch\|extra\|lang_pack, os: Os, lang, name, size: Bytes, downloaded: Bool, verified: Bool? }>` | event | `download --dry-run`, `verify` |
| `game.dlc(id)` | `List<Dlc{ id: GameId, title, owned: Bool, installed: Bool, download_size: Bytes, disk_size: Bytes, in_this_build: Bool }>` | event | `linux-app dlc list` |
| `game.saves(id)` | `{ state: in_sync\|to_pull\|to_push\|conflicts\|disabled\|no_remote_config\|unchecked, last_sync: Time?, counts{pull: Number, push: Number, delete: Number, conflict: Number}, files: List<SaveFile{ display_path, action, conflict: Bool, local_time: Time?, cloud_time: Time? }>, quota: Bytes?, checked_at: Time?, notes: List<Text>, skipped: List<SkippedLocation{ name, reason }>, cloud_writes: Bool }` | on demand + event | `saves status`, `saves locations` |
| `game.snapshots(id)` | `{ auto: Bool, items: List<Snapshot{ n: Number, date: Time, kind: initial\|manual\|auto, label, build, dlc_count: Number, exclusive: Bytes?, estimate: Bool }> }` | event | `snapshot list` |
| `game.runner(id)` | `{ platform: linux\|mac, renderer, renderer_options: [Text], runtime{id, version}, runtime_options: [Text], display{mode: wayland\|x11, hdr: Bool, monitor?}, galaxy{setting: on\|off\|default, state: signed_in\|signed_out\|not_installed, on: Bool}, wrapper: [Text], args: [Text] }` | event | `compat`, `galaxy`, `display`, `args`, `wrapper` |
| `game.env(id)` | `List<EnvVar{ name, value: Masked<Text>, source: default\|renderer\|compat\|override\|launcher\|protonfix, beats: [source], locked: Bool, own: Bool, stray: Bool, stored: Text }>` | event | `env list` |
| `game.exes(id)` | `List<Exe{ n: Number, name, category, primary: Bool, launched: Bool, bits: Number }>` | on demand | `exes` |
| `game.doctor(id)` | `{ checked_at: Time?, summary{ok: Number, warn: Number, fail: Number}, checks: List<Check{ name, result: ok\|warn\|fail, message, hint, fix: ActionRef? }> }` | on demand | `linux-app doctor`, `mac-app doctor` |
| `game.compat(id)` | `{ items: List<CompatValue{ key, value, source }>, protonfix: Text?, checked_at: Time? }` | on demand | `compat` |
| `game.recipes(id)` | `List<Recipe{ slug, rank: Number, steps: [{verb, applied: Bool, reason}] }>` | on demand | `recipes list/show` |

`game.builds` lists the builds of one system's listing: `os` is `windows` (also when left out,
since a compatibility app runs the Windows build on either system) or `mac`. GOG lists
no builds for any other system, so `linux` gives an empty list.

`game.compat` is for skins that want to show the compatibility settings of a game; no
built-in skin does, as the runner and environment cards carry what a player acts on.

In `game.runner`, `galaxy.setting` is the game's own and `galaxy.on` is whether the next
launch runs Comet: false when none is installed, as a launch downloads none.
`galaxy.state` `signed_in` means a GOG session is stored, not that it was checked.
When `platform` is `mac`, `display.mode` is always `x11` and means nothing.

### 3.4 Jobs

Live job sources update at most 10 times a second each, and keep only the newest value
(design 25 §3).

| Source | Shape | Live | From |
|---|---|---|---|
| `queue` | `List<Job>` | live | `ProgressEvent`, depot and `Work*` events |
| `queue.summary` | `{ active: Number, queued: Number, unfinished: Number, rate: Bytes?, rate_limit: Bytes?, current: Job? }` | live | same |
| `job(id)` | `Job` | live | same |
| `job.log(id)` | log lines, **only** through the app-owned `log-view` widget | live | run logs, setup output |

`Job` = `{ id: JobId, kind: download|update|setup|dlc_add|dlc_remove|saves|runtime_install|move|rollback|verify|snapshot|remove,
game: GameSummary?, state: queued|running|paused|failed|done|cancelled, steps: List<Step{ name,
state: done|now|pending|failed|asks_first, took: Duration? }>, bytes: Bytes?, total: Bytes?, rate: Bytes?, eta: Duration?, fraction: Fraction?,
files: List<FileProgress{ name, bytes: Bytes, total: Bytes, chunks_done: Number, chunks_total: Number, state }>, error: ErrorView?, stoppable: Bool }`.

A depot download is a job of kind `download`; the game's `lane` says which way it was fetched.

A job's `bytes` is null while it counts no bytes (a step that only runs something, a
saves job), and its `rate` is null while it measures none: a skin hides such a figure,
never shows it as zero. `eta` is null without a rate. A download, a set-up and a runtime
install count bytes and a rate while they fetch; a check counts the bytes it reads; an
update and a DLC change count them while they download, and only bytes while they lay
the files; a move counts them while it copies, and only `fraction` while it checks the
copy. A job that has ended has no rate or ETA, and one that is done has all its bytes.
`queue.summary.active` counts the running jobs and `queued` the waiting ones.
`unfinished` is how much the queue still holds: the running, waiting and paused jobs,
not the ones that are done, failed or cancelled. It is what a queue badge shows, since
a skin can't add the counts itself.

`queue.summary.rate` is the sum of the running jobs' rates, null when none of them
measures one.

While `stoppable` is false the job is in a step that must not be cut short: the app refuses
`job.cancel` and `job.pause` for it and refuses to close its window, and a skin shows
neither button.

Every long-running action becomes a job. A skin may draw the step list as a list, a row of
pads or a table of contents (§5: these are stock components).

### 3.5 Machine and settings

| Source | Shape | Live | From |
|---|---|---|---|
| `updates` | `List<UpdateHint{ game: GameSummary, from, to, state: available\|not_checked, size: Bytes?, removes_dlc: Bool }>` | on demand + event | `update`, `builds --installed` |
| `apps` | `List<App{ game: GameSummary, entry_kind: menu\|app_bundle, runtime, renderer, dlc: Number, size: Bytes, last_launch: Time? }>` | event | `apps list` |
| `runtimes`, `renderers` | `List<CatalogEntry{ id, latest, cached: [Text], latest_cached: Bool?, used_by: [GameSummary], os: Os }>` | on demand | `runtimes list`, `renderers list` |
| `doctor.all` | `List<{ game: GameSummary, summary{ok: Number, warn: Number, fail: Number} }>` | on demand | `doctor` for every app |
| `settings` | `List<Setting{ key, type, value, default, source: file\|env\|default, description, choices: [Text]?, restart: Bool }>`; `value` and `default` are text, a number or a yes/no, as `type` says; `value` is the settings file's as last read, and `restart` says this run still uses another value until the app is started again | event | `config get` |

A `runtimes` or `renderers` entry's `os` is this machine's system: the shelves list what
this machine has cached, so every entry is for it.

The app asks no one for newer versions, so `latest` is the version the catalog pins for the
entry, or `not checked` for an entry with no pin. `latest_cached` says whether installing the
latest would fetch anything: `false` when nothing is cached or the pinned version isn't,
`true` when the pinned version is, and null when that isn't known (no pin, something cached).
A skin offers "Install latest" as the main key only on `latest_cached == false`.

### 3.6 Plan previews

| Source | Shape | Live | From |
|---|---|---|---|
| `plan.preview(action, args)` | `Plan`, or null when the action has nothing to do | on demand; recomputed on events that touch the game | the action's `--dry-run --json` |

`Plan` = `{ verb ("Update"), title ("Update to 1.5.0?"), tier, steps: List<PlanStep{ kind:
download|replace|delete|snapshot|move|info, text, bytes? }>, totals{ download?, disk_delta? },
warnings: [Text], reversible }`.

- **A preview is read-only.** It lets a skin place a plan inline, for example the
  update-all card on the Updates page, before the user asks.
- **It is only ever shown through the app-owned `plan-card`.**
- **Confirming it runs the real action.** The action re-plans and refuses if the plan
  changed meanwhile (design 25 §4).

### 3.7 What no source ever contains

1. **Credentials.** OAuth tokens, the login code, cookies, client secrets and password
   values are not fields of any source. They aren't masked; they are absent. `auth.*`
   settings are left out of `settings`.
2. **Secret env values in clear.** A variable is secret by the CLI's `is_secret` rule: its
   name contains TOKEN, SECRET, PASS, KEY, CREDENTIAL, AUTH, PRIVATE, SESSION or
   COOKIE. Its value is `Masked`. The clear value exists only inside the app-owned
   `env-table` after an explicit reveal.
3. **URLs.** CDN, store and API links stay inside the app. A skin opens a page with
   `app.open_url(kind)`.
4. **Paths**, except as `display_path`: home shortened to `~` and scrubbed like CLI
   output. No action takes a path from a skin.
5. **Raw errors.** Errors arrive as `ErrorView{ class, title, message, hint, exit_class }`,
   in gogo's own words and scrubbed (07 §4). Where an error's or a doctor check's text is
   the core's own and names a folder outside home, even one of a single part, the whole
   line is replaced: part by part a name with a space would leave its tail, and these
   fields can be copied (§4.1).
6. **Characters that hide or reorder text.** Text from GOG or from this machine (titles,
   names, versions, descriptions) is cleaned before a skin or the app's own cards,
   questions, errors, menus and notes show it, and before it is copied (a text field's start
   value and a revealed env value stay exact, being what is stored). Removed: control
   characters, every format character (general category Cf: the direction marks,
   embeddings, overrides and isolates, the soft hyphen, tags) and every other
   Default_Ignorable_Code_Point, and three more that draw blank though they are neither:
   U+2800 (the blank braille pattern; the other patterns stay), U+FFFC and U+1D159.
   Some stay where they draw or spell something: the Syriac abbreviation mark; the Arabic
   number signs, the end of ayah (U+0600–0605, U+06DD), U+08E2 and the Kaithi number signs
   (U+110BD, U+110CD) only right before a decimal digit; a zero-width joiner or non-joiner
   between two visible non-ASCII characters (an emoji sequence, Persian, Indic scripts); a
   variation selector right after a character that takes one (an emoji, a CJK ideograph);
   a Mongolian free variation selector (U+180B–180D, U+180F) right after a Mongolian
   letter; and an Egyptian hieroglyph format control (U+13430–1343F) between two
   hieroglyphs. Each of these is dropped anywhere else. A letter keeps at most 4 combining
   marks, counted in its canonical decomposition, so a precomposed letter's own marks are
   among the 4.
   The cleaning comes before the checks of 2–5, so an invisible character can't carry an
   address or a secret's name past them.
7. **Right-to-left text in sentences and paths.** After cleaning, the app puts each stretch
   of right-to-left text in a sentence of its own, or in a path it shows, in an isolate
   (FSI…PDI), ending a stretch at a path separator (and taking the ASCII digits right
   after a sign written before a number, so the two shape together), so a title or a
   folder can't reorder what is around it. Text without right-to-left characters is
   unchanged. This covers the app's own sentences, the palette's labels, the file names
   and the game title of a job row, the title in a skin import offer and, in a skin, each
   `{…}` joined into a text with other words (`"Install {g.title}"`, also a `card`'s
   `title` and `link`). Not isolated, because the skin computed it first: a text that is
   one `{x}` alone, a value kept in a `let` or passed as a component parameter and drawn
   bare, and an `env-table`'s title. The values an expression compares, searches, sorts or
   trims never have the marks. Nor do the accessible names of a `button`, `chip`,
   `display`, `menu`, `item` or `field` (each is the text without them), or a log line (the
   log gets the cleaned text on one line). A confirmation typed back is compared without
   the isolates, joiners, variation selectors and the format signs kept above, both sides
   composed (NFC).

## 4. Actions

An action is invoked by name from a bound user input (S4). It has typed parameters, a
**kind** and a **tier**.

- **Kind:**
  - `immediate`: does it now.
  - `plan`: the app computes a plan, shows it, and runs it only after confirmation.
  - `prompt`: the app collects input in its own dialog first.
  - `job`: starts a job, possibly after a plan.
- **Tier:**
  - `safe`: reversible or trivially undone.
  - `confirm`: the plan must be confirmed.
  - `destructive`: strong confirmation (S6).
  - `gated`: also needs a setting to be on, such as cloud writes.

**The app decides kind and tier from the computed plan, never from the skin.** The tables
below give each action's usual kind and tier, but some depend on what the plan turns out
to contain:
- `game.update` is destructive when its plan removes DLC or downgrades, and so is
  `updates.apply_all` when that is true of any game in the batch;
- `runner.set_runtime` becomes plan → job when a download is needed, and
  `runner.set_galaxy` becomes a plan when Comet must be downloaded;
- `game.move` is destructive when its plan crosses filesystems (snapshots are deleted);
- `account.sign_out` is destructive with `purge_state`.

The app plans first, then applies the strongest tier the plan calls for. A skin can't ask
for a weaker one; nothing in the format can name a kind or a tier.
- A plan that changes anything is always shown and confirmed, even for an action that is
  usually immediate (S5). A plan with nothing to do runs nothing.
- A `gated` action is refused while its setting is off. The app checks the gate before it
  plans, whatever the skin binds.

**Input variables.** Two names are bound to a control's input when its action fires:
- `value`: the option a `select` was set to;
- `on`: a `toggle`'s state before the input.

Only `toggle` and `select` have an input, so only their `args` may use these names. An arg
that uses one is evaluated at input time, not when the route binds. The loader rejects them
on any other element.

**Results.** Every action returns `Accepted`, `Refused(ErrorView)` or `Cancelled`.
- A skin can bind an action's read-only `busy` and `last_error`.
- All results land in sources.

### 4.1 Navigation and shell

| Action | Params | Kind / tier |
|---|---|---|
| `nav.go` | `route, params` | immediate / safe |
| `nav.back` | — | immediate / safe |
| `palette.open` | `scope?` | immediate / safe (the app-owned palette; `scope` is not used yet) |
| `account.menu` | — | immediate / safe: opens the app-owned account menu (who is signed in, sign in or out, which lead to the `account.*` actions below), by the control that asked or at the window's top right (design 25 §4) |
| `ui.set` | `var, value` (skin-local state only) | immediate / safe |
| `clipboard.copy` | a listed field | immediate / safe |

**What `clipboard.copy` may take.** A skin can't put text of its own on the clipboard: the
argument is a plain field path to one of these fields, named here by the shape that has
them (a GameSummary is wherever a game appears): `GameSummary.id`, `GameSummary.title`,
`game.slug`, `game.developer`, `game.publisher`, `BuildRef.version`, `BuildRef.build_id`,
`Build.version`, `Build.build_id`, `account.username`, `ErrorView.title`,
`ErrorView.hint`. Nothing else may be copied: in particular no environment value, runner
argument or wrapper, setting, path or note, and neither the message of an error nor the
message or hint of a doctor check, since the core's own words fill those in and can quote
a path or a runner's arguments (the title and hint of an error are the app's own phrases).
The list can grow in a minor version.

- The loader refuses a literal, a template, an expression, `else`, `? :`, a call, a route
  parameter and a `value` or `on` input (design 27 §7).
- The value must be traced to a source: through `let`, `each`, `where`, `sort`, `take`,
  `skip`, `first`, component parameters and forwarded `args`. What can't be traced is refused.
- Text borrowed with `use default` can't copy: the action is refused when the route is
  bound, however it and its argument got there.
- The binder marks the argument when the skin wrote it as a plain field path, and the model
  refuses `clipboard.copy` without that mark: a call built anywhere else (a palette entry,
  the app's own code) can't copy. Only the binder makes the mark, and a test keeps every
  other source file from making one.
- The app writes it as one line, without control or direction characters, cut at a bound,
  and never logs it (design 25 §4).

### 4.2 Account

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `account.sign_in` | — | prompt / safe | The app opens GOG's page in the browser and shows its own code dialog. The code never enters the skin |
| `account.sign_out` | `purge_state` | plan / confirm; destructive with `purge_state` | The plan lists what is deleted. Refused while a job is queued, running or paused, or a sign-in is under way (design 25 §7) |
| `library.refresh` | — | immediate / safe | |
| `updates.check` | — | immediate / safe | Asks GOG about every game set up for Linux, as `builds --installed` does, and reads the size and removed DLC of each newer build. `updates` is read again after each game |

### 4.3 Play, files, verify

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `game.play` | `id, exe?` | immediate / safe | Refused while running (the launcher, or anything in its prefix), while the app is setting the game up or rolling it back, and after a DLC change or rollback that stopped part way. Set-up that is due runs in the launcher, as from the menu entry. With `exe`, as `exe.run`. On macOS it starts the game's app, and `exe` is refused. While a game is starting, actions that change it are refused |
| `game.download` | `id, selection: {os, lang, kinds, dlc}?` | plan → job / confirm | Without a selection: installers for this system (Windows ones, with a warning, when the game has none) in the configured language, no extras and no DLC. The plan shows size and the disk check. Too little space → `Refused` (class Disk) |
| `game.verify` | `id` | job / safe | Checks the downloaded installer files, as `gogo verify` does; not a built game's. Corrupt files end the job `failed` (class CORRUPT) and offer `game.verify_fix`. Nothing downloaded → `Refused`. `game.files.verified` says what this session's check found |
| `game.verify_fix` | `id` | plan → job / confirm | The plan lists files to re-download, whole, from what the last check of this session found; without one → `Refused` |
| `game.open_folder` | `id, which: game\|prefix\|logs\|saves` | immediate / safe | The app resolves the path; the skin never sees it. A folder that isn't there is refused. `game` is the built game's files, else its downloads; the other three are Linux only |

### 4.4 Builds and updates

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `game.update` | `id, build?` | plan → job / confirm; **destructive** if the plan removes DLC or downgrades | The plan shows size, files changed or removed, a snapshot first, and DLC removed. With DLC removal the default answer is no, as in the CLI |
| `updates.apply_all` | `ids?` | plan → jobs / confirm; **destructive** if the plan removes DLC or downgrades | One combined plan card. One game that loses DLC or downgrades makes the whole batch destructive. Without `ids`, the games known to have a newer build; the card says how many were never checked and why any other is left out. A destructive batch asks for a hold. Offline-installer games are not taken without `ids`. One job per game, one at a time |
| `game.update_finish` | `id` | plan / confirm; **destructive** if the plan removes DLC or downgrades | For half-laid updates (`game(id).update_state == half_laid`). Refused when files it needs are gone. Finishing an update that takes DLC out is destructive: the title is typed |
| `game.update_undo` | `id` | plan / confirm | Refused once the new build is recorded. After an undo the game can't be updated in place until it is set up again, and the card says so. A stopped download (`download_stopped`) is continued by `game.update` |

### 4.5 Set up for this machine (Linux, Mac)

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `game.build` | `id, platform, runtime?, renderer?, dlc?, lang?, build?` | plan → job / confirm | An omitted `runtime`, `renderer`, `lang` or `build` takes `linux-app`'s default, shown on the card (no picker yet). `runtime` takes a catalog id only: a `path:` runtime is refused and stays a CLI feature. An omitted `dlc` takes every owned DLC of the build; a rebuild keeps its recorded set. D3DMetal consent, Galaxy `ask` and the other asked-once choices are app prompts, all asked before the plan card |
| `game.setup` | `id` | plan → job / confirm | It can download a runtime and create a prefix. Its questions are asked before the plan card |
| `game.move` | `id, target: default\|chosen` | plan → job / confirm; **destructive** across filesystems (snapshots are deleted) | The folder is chosen in the desktop's own dialog, else typed in the app's. Across filesystems the title is typed and the card names the snapshots deleted. The job can be cancelled while it copies. `default` for a game already there → `Refused` |
| `game.remove` | `id, keep_override` | plan / **destructive** | Deletes prefix and saves; refused while running. The title is typed. Saves set aside by rollbacks are kept. Runs as a `remove` job that can't be stopped once started |
| `apps.prune_orphaned` | `keep_override` | plan / **destructive** | The games whose menu entry is gone, listed on the card, after a hold; a `remove` job each. None → says so |
| `runner.set_renderer` | `id, renderer` | immediate / safe | Applies on next launch |
| `runner.next_renderer` | `id` | immediate / safe | None left → `Refused` |
| `runner.set_runtime` | `id, runtime` | immediate, or plan → job if a download is needed / confirm | |
| `runner.set_display` | `id, mode?, hdr?, monitor?` | immediate / safe | |
| `runner.set_galaxy` | `id, on\|off\|default` | immediate; plan if Comet must be downloaded | |
| `runner.edit_args`, `runner.edit_wrapper` | `id` | prompt / safe | App-owned input with the CLI's validation |
| `env.edit` | `id, name?` | prompt / safe | App-owned editor. `name` must be an existing row of `game.env(id)` (bound as `{row.name}`); without it the editor asks for a new name itself. Launcher-owned names refused |
| `env.unset` | `id, name` | plan / confirm | `name` must be an existing `game.env(id)` row. Confirm, because unsetting an override can lose a value (a secret can't be shown again) and changes how the game starts; the plan names the variable and what takes its place |
| `env.remove` | `id, stored` | **app-only** | Not bindable by skins; only the env widget's own Remove, on a row whose name is not a valid variable name (`stray`: outside `[A-Za-z0-9_]`, a leading digit or empty) that the user's own layer sets. `stored` of such a row is `x` and the hex of the stored name's bytes, at most 256: the name is taken byte for byte, never by the escaped name the row shows. It needs and shows no value; a plan and a confirmation name the escaped name |
| `env.reveal` | `id, name` | **app-only** | Not bindable by skins; only the env widget's own control |
| `exe.run` | `id, n` | immediate / safe | `n` is a `game.exes` row's. Refused as `game.play` is; the launcher also refuses it while set-up is pending. A run that ends with an error is said. Linux only |

### 4.6 DLC

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `dlc.add` | `id, dlc: [id]\|all` | plan → job / confirm | `dlc` is required: there is no app picker yet, so a skin has a control per `game.dlc` row and one for `all` (every owned DLC of the installed build that isn't installed). `[id]` takes one id too, so a row can name its own DLC. Installer-lane games with no recorded language are asked for it before the card |
| `dlc.remove` | `id, dlc: [id]` | plan → job / **destructive** | The plan warns that saves made with the DLC may not load |
| `dlc.finish` | `id` | plan → job / confirm; **destructive** if the plan removes DLC or downgrades | Does exactly the change that stopped (`game(id).dlc_state` says which way). Finishing a removal asks for the title |
| `dlc.abandon` | `id` | plan / **destructive** | Gives up the stopped change, after a hold; offered while `game(id).dlc_abandonable`: an offline-installer change, or a depot download that changed no game file (design 19 §8.1) |

`dlc.add`, `dlc.remove` and `dlc.finish` are refused while the game runs or starts and
while anything but a plain download of it is queued or running. An update that stopped is
not theirs: `game(id).update_state` says that one.

### 4.7 Snapshots

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `snapshot.create` | `id` | prompt → plan / confirm | Label prompt; the plan notes a subvolume conversion if needed |
| `snapshot.delete` | `id, n: [n]` | plan / **destructive** | Always asks; `initial` is named. A single `n` is a list of one |
| `snapshot.rollback` | `id, n, drop_saves` | plan → job / **destructive** | The plan shows the pre-rollback snapshot and the newer saves copied aside |
| `snapshot.set_auto` | `id, on` | plan / confirm (on), immediate (off) | |

### 4.8 Cloud saves

| Action | Params | Kind / tier | Notes |
|---|---|---|---|
| `saves.check` | `id` | immediate / safe | Refreshes `game.saves` |
| `saves.pull` | `id, prefer?` | plan → job / confirm; destructive if it replaces or deletes saves (a 1 s hold) | Conflicts open the app-owned resolver; refused while the game runs |
| `saves.push`, `saves.sync` | `id, prefer?, no_delete?` | plan → job / **gated** + confirm; destructive if it replaces or deletes saves | Gated by the cloud-writes setting (the GUI's `GOGO_CLOUD_WRITES=1`). The game's title is typed when a cloud save is replaced or deleted, else a 1 s hold |
| `saves.backup` | `id` | plan → job / safe | A full copy of the game's cloud saves in a new folder (design 22 §7.5); the plain card with the file count and download size. Only reads, so not gated by cloud writes and not refused while the game runs; the job can be cancelled |

`game.saves(id).cloud_writes` says whether the gate is open, the same for every game, so
a skin can leave Push and Sync out and say why (#634).

**How strongly a saves run is confirmed** follows what it loses and whether it can be
had back:

- Only adding files: the plain plan card.
- Overwriting or deleting saves on this machine only (a pull, or a sync that uploads
  nothing over anything): destructive, with a **1 s hold**. It can be undone: a
  `cloud-pull` snapshot where the game has snapshots, and a backup of every file, are
  taken before the first write.
- Overwriting or deleting saves in the cloud (a push, or a sync that does): destructive,
  with the **game's title typed**. Other machines read the cloud and nothing in the app
  restores it, though a copy of each replaced object is kept on this machine.
- A run that does both takes the typed title.

### 4.9 Queue and machine

| Action | Params | Kind / tier |
|---|---|---|
| `job.pause`, `job.resume`, `job.retry` | `job` | immediate / safe |
| `job.cancel` | `job` | immediate / safe (state stays resumable, like Ctrl C) |
| `queue.set_rate_limit` | `rate: Bytes?` | immediate / safe |
| `runtimes.install`, `renderers.install` | `id, version?` | plan → job / confirm |
| `runtimes.prune`, `renderers.prune` | `unused\|id` | plan / confirm (never removes versions in use) |
| `doctor.run` | `id?` | immediate / safe |
| `doctor.stop_leftovers` | `id` | plan / confirm (Linux; the card names each process; refused while the game runs) |
| `settings.set` | `key, value` | immediate / safe, **only for the skin-settable keys below**; validated like `config set` |
| `settings.set_app` | `key, on` | **app-only** (not bindable by skins: only the `setting-toggle` widget's own switch runs it, for a key the app has a toggle for) |
| `settings.open_file` | — | immediate / safe |
| `app.open_url` | `kind: store_page\|support\|login\|docs, id?` | immediate / safe (the app makes the address; `store_page` needs `id`, the others take none) |

`doctor.stop_leftovers` is `confirm`, not `destructive`, though it kills processes: they
are what a game that has exited left behind, as no launcher or one-off run of it lives,
and nothing on disk is removed. The card names each one and warns that unsaved progress
is lost, and it asks for the same fresh press as any plan.

**Skin-settable settings.** `settings.set` from a skin accepts only an allow-list of keys
that change looks or comfort, never safety. In contract 1.0 these are:

- the GUI's own appearance keys, added with the GUI: `gui.skin`, `gui.mode` (system,
  dark or light), `gui.reduced_motion`, `gui.big_screen`;
- `download.limit` (05; also reachable through `queue.set_rate_limit`, which saves it the
  same way).

A setting is **app-only** when it gates an action, weakens a confirmation, or sends the
user's data to GOG. Examples are the cloud-writes gate on `saves.push`/`saves.sync`, anything
that skips a prompt or a plan, auth settings, and `gameplay.report_sessions`, which reports
the play sessions to GOG (`docs/24-gog-playtime.md` §8). Today the cloud-writes gate is only
the `GOGO_CLOUD_WRITES=1` environment variable; its settings key, `cloud_saves.writes`, is
reserved as app-only now, so S21 covers it as soon as a settings route can change it. Only an
app-owned control changes an app-only setting: the `setting-toggle` widget (§5), which a skin
places on its settings route and whose label, hint and switch are the app's; its switch runs
`settings.set_app`. A setting that sends the user's data (`gameplay.report_sessions`) is
turned on only from the app's own confirmation dialog, which the switch opens: no skin styles,
places or covers it, and its confirm is answered through the safety flow (design 25 §4), with
Cancel the default. Turning it off is one press. The validator rejects a skin that binds `settings.set` to a key
outside the list (S21). The list only grows in minor versions (§8).

### 4.10 Deliberately not actions

- Anything that takes a path, URL, shell command or environment value **from the skin**.
- Reading a secret, the clipboard or any file.
- Changing an app-only setting (§4.9, S21).
- Starting another skin, loading code, or changing the active skin's files.
- The CLI's internal commands (`__shim`, `__pe-scan`) and `completions`.

## 5. App-owned widgets

Some widgets carry the safety flow or secrets, so the app draws them. Each reads only
semantic tokens (§6.1). They come in three **depths**:

| Depth | A skin may change | A skin may not change |
|---|---|---|
| **A. Tokens only** | colours, fonts, radius, elevation and motion, through semantic tokens | layout, parts, wording, placement (always modal, centred) |
| **B. Parts + variants** | A, plus per-part styles (fill, border, font, padding, effects), a fixed set of variants, and placement (inline slot or modal) | content, order, which buttons exist, key bindings, masking |
| **C. Stock** | everything: these are ordinary components in the default skin, which a skin may copy, change or replace | — (they carry no safety duty) |

| Widget | Depth | Parts / variants | Notes |
|---|---|---|---|
| `plan-card` | B | parts `frame, body, header, title, badge*, steps, step, step.kind-icon, totals, warning, footnote, actions, confirm, cancel`; variants `labels: verb\|generic`, `layout: stacked\|side`, `markers: number\|arrow\|none`, `density: full\|compact`; placement `inline(slot)` or `modal` | Content and wording come from the `Plan`. "Nothing changes until you confirm" is always shown. Enter confirms, Esc cancels |
| `confirm-destructive` | A | — | Always modal. Typed confirmation (the game's title, or its id when a plan has no title) or a 1 s hold, chosen by the app per action |
| `prompt` | B | parts `frame, label, field, hint, error, ok, cancel` | Validation is the CLI's |
| `secret-input` | A | — | Sign-in code, env value edit. The input never enters the binding scope |
| `picker` | B | variant `layout: list\|grid\|keys` | Choices inside a plan flow (runtime, renderer, build, DLC). Skins build their own selectors for immediate actions from `game.runner` |
| `saves-conflicts` | B | parts `row, side.local, side.cloud, choice` | One decision per file; nothing applied until all are decided |
| `env-table` | B | parts `frame, header, title, row, name, value, source, masked, reveal, edit, unset, add, menu`; variant `row-actions: inline\|menu` | Masking and reveal are the app's: `reveal` is on each masked row and becomes Hide. Off Linux, and for a Mac build, the table has none of its controls (`reveal`, `edit`, `unset`, `add`, `menu`): it is there to read, and a secret stays masked. A reveal shows `GAME TITLE › NAME = value` for 30 s at most, inside the widget only, one at a time, in the app's own look (its fill, colour and size). That lead, with the title the app resolves from the table's game, is what says whose value it is: the page around it is the skin's, which sets the route and writes the titles, so nothing on it is a promise. The reveal also works only on the game route, in a table for the route's game; the app masks it earlier whenever something else takes the screen or the attention. Of a skin's style, `reveal`, `value` and `masked` take only colours, border, radius, box shadows and the font, its size bounded: their place and size are the app's. The table is drawn and hit after the whole page and its look is judged as one (S7): a part that is not fully opaque, is offset, taken out of its place or has a negative margin, or text under 4.5:1, gives the app's own look for the whole table (`env_table_look_fallback`). A Reveal does nothing while a name or value is outside its own row (design 25, "As built: the env table"). Its own controls run `env.edit` (a row, or `add` without a name) and `env.unset` (a row the override sets, `own`); with `menu` those two are behind the row's `menu` button. A row with a name that is not a valid variable name shows it spelt out (`\u{..}`), a line that says why it can't be edited or revealed and where it comes from (the `source` part's style), and, when the user's own layer sets it, a Remove in the `unset` part's place that runs `env.remove` |
| `setting-toggle` | B | parts `frame, label, switch, hint`; placement `inline(slot)` | One app-only setting that is on or off (§4.9), named by `setting=` (today `gameplay.report_sessions`). The label, the hint and the switch's state are the app's, read from the `settings` source; a skin styles the parts and places the slot. The switch runs `settings.set_app` and nothing else; it is the whole line (label, track, state word), at least 24 px tall. Of a skin's style, `switch` takes only paint. S7: parts fully opaque, not offset, no negative margin; text at least 11 px and at 4.5:1 on the fills under it; the knob and the track's edge or fill at 3:1. A look that fails is the app's own, and the loader's report warns (`toggle_look_fallback`). A key the app has no toggle for is a bind error. A system that does not offer the setting (reporting on macOS, noosxe/gogo#1200) lists no row for it in `settings`, and the widget is left out: a skin hides its own heading with `when=` on that row, as the built-in skins do |
| `log-view` | B | parts `frame, line, line.warn, line.error, timestamp` | Virtualised, scrubbed text; skins never get log lines as data |
| `error` | B | parts `frame, title, message, hint, actions` | The class word is always shown |
| `toast` | B | parts `frame, icon, title, message, action, dismiss`; variant `corner: bottom-right\|bottom-left\|top-right\|top-left` | Start, finish and failure only. Always an overlay on top of the page, never inline; the corner defaults to `bottom-right` |
| `palette` | B | parts `frame, field, item, item.key-hint, group` | Ctrl K (Cmd K on macOS) always opens it (S19). The app builds its entries: a skin can open it and can't add, hide, reorder or relabel them. Drawn in fixed colours for now |
| `focus-ring` | A (a skin may draw its own) | — | If a skin's focus style fails S13, the app's ring is drawn on top |
| `step-list`, `progress`, `chunk-bar`, `game-card`, `tabs`, `status-badge`, `meter` | **C** | — | Stock components in the default skin |

- **Popup styles** (not a widget: it has no element, parts or variants, so it is not in the table). The skin styles `popup` (the box), `popup.item`, `popup.item.chosen` and `popup.hint` for what the app draws for every skin `menu` and `select` (design 25, "As built: popups"). A skin may style it, never place or size it: only fills, borders, radius, drop shadows and the font reach it. Rows have a fixed 6 px radius, a fixed height and fixed padding. Bounds: text 11–24 px, tracking -0.05–0.3, stretch 75–125, line height at least 1, weight at least 300; a border or ring at most 4 px; the box has no ring, and the app draws the focused row's ring at a fixed 2 px, the skin setting only its colour (the `ring` of `popup.item.chosen`, else the item's colour); a radius at most 16 px; drop shadows with offset and blur at most 16 px and spread at most 4 px, and no inner shadow, glow or other effect; no shadow on the chosen row. S7: text at 4.5:1 on the fill under it, a border and the ring at 3:1, the chosen row set apart from the box by 3:1 of fill or of border, and fills opaque solid. A look that fails is the app's own as a whole, and the loader's report says which style and check failed (`popup_look_fallback`). Missing styles are derived: text the app's own 14 px, and a chosen style with no fill, like a missing one, is the item's colours swapped. Not the account menu or the palette.
- **What the prototype has proven.** `plan-card` with `placement=inline`, the `labels`,
  `layout` and `markers` variants, and the parts `frame, body, header, title, badge, steps,
  step, footnote, actions, confirm, cancel`. `env-table` with every part listed here except
  `source`. `env-table` is built, with all its parts and variants, and so is `setting-toggle`. Everything else in this table is
  **specified but not yet built**: the other widgets, `placement=modal`, `density`,
  `step.kind-icon`, `totals` and `warning`. PR B2 encodes the table, and each is reconciled when its widget
  is built.
- **Optional parts** are the ones marked `*`. A skin may hide them with
  `part "badge" hidden=#true`. Every other part is always drawn. The plan card's `footnote`
  and `confirm` can never be hidden, and the loader rejects a skin that tries (S5).
- **Unknown names are load errors**, whether a part name or a variant value.
- **`data-table` is a built-in element of the format, not a widget** (design 27 §5.4). It
  carries no safety duty.

## 6. Tokens, routes and skin state

### 6.1 Semantic tokens

App-owned widgets read only these. A skin may define any number of its own tokens, and
app widgets ignore those.

- **Colours:** `bg0 bg1 surface raised border outline text-hi text-md text-lo accent
  on-accent focus success warn error info scrim`, plus status tones `tone.ready
  tone.running tone.downloading tone.setting_up tone.update tone.failed
  tone.not_installed tone.queued tone.paused`.
- **Type roles:** `font.display font.title font.body font.label font.mono`, each with
  family, size and weight.
- **Shape:** `radius.sm/md/lg`, `space.1…8`, `elevation.0…3` (a number), `stroke.thin/thick`.
- **Motion:** `motion.fast/normal/slow` and `easing.*`, whose value is one of `linear`,
  `ease`, `ease-in`, `ease-out`, `ease-in-out`.

Every `Status` value has exactly one tone, and `update_available` uses `tone.update`. A
skin that doesn't define `tone.queued` or `tone.paused` gets `text-lo` for queued and `warn`
for paused.

Effects use CSS units, so every renderer draws the same width (design 27 §6). Borders
take layout space (CSS `border-box`).

### 6.2 Routes

The set is fixed. A skin covers some or all of them; the rest fall back (§8).

| Route | Params | Sections (shown as tabs, one long page, or merged; the skin's choice) |
|---|---|---|
| `shell` | — | the frame: navigation, account, transfer strip, key hints |
| `sign-in` | — | |
| `library` | `filter?, view?` | |
| `game` | `id, section?` | `overview, builds, dlc, saves, snapshots, setup, files` |
| `queue` | — | |
| `updates` | — | |
| `saves` | — | every game's cloud saves |
| `apps` | — | installed Linux games and Mac apps |
| `runtimes` | — | runtimes and renderers |
| `doctor` | `id?` | |
| `settings` | `group?` | |
| `about` | — | licences and the contract version; content is the app's |

Dialogs are not routes. The plan card, confirmations, prompts, picker, conflicts, palette
and errors are app-owned widgets (§5) that a skin places or styles.

v1 skins can't add routes. They may merge, split and reorder the sections inside a route.

### 6.3 Big screen

- `app.big_screen` is a source flag, not a separate contract.
- A skin may provide a `big-screen` variant per route: **planned**, the format has no
  syntax for it yet. A skin can already adapt with `app.big_screen`.
- Without one, the app scales the normal route by 1.75× and adds the safe area, 5% of the
  window at each edge. It scales less where the window has no room, so that the route is
  never laid out smaller than the smallest window (design 25 §9).

### 6.4 Skin-local state

A skin may declare typed local variables, such as `view: grid|list = grid` or
`tab: section = overview`.
- Only `ui.set` from user input writes them.
- They are persisted per skin (design 25 §9).
- They hold only enum, bool, number or short literal values, never data from sources.

That is enough for view toggles and remembered tabs, with no scripting.

## 7. Safety invariants

Numbered so tests can name them (08 §7). "Skin" means any skin, the default one included.
Where each is enforced is in design 25 §4.

- **S1. No credentials in any source.** Serialising every source over a fixture account
  with known token, code and password strings finds none of them.
- **S2. Secret env values are masked.** In `game.env`, secrets follow the CLI's
  `is_secret` rule. Only `env-table` draws the clear value, after a reveal, and it never
  enters the binding scope.
- **S3. No path, URL or command comes from a skin.** No action parameter has a path, URL,
  shell or free env-value type. Folders and web pages are opened by `kind`.
- **S4. Actions fire only from user input.** An action runs only when a click, key or
  activate event lands on an element whose binding names it. Never from load, conditions,
  timers, focus or hover, and at most one action per input event.
- **S5. Every action whose computed plan is non-empty shows its plan first.** Whatever
  the action's usual kind (§4), if the app's plan for it would change anything, nothing
  changes until the user confirms on the app-owned `plan-card` confirm control, or presses
  its Enter binding while it has focus. A skin button can call an action; it can never *be* the confirmation.
- **S6. Destructive actions need strong confirmation.** A typed name or a 1 s hold on
  `confirm-destructive`. The default answer is no.
- **S7. App widgets stay legible.** At load the app checks the tokens and part styles of
  every app-owned widget:
  - text contrast ≥ 4.5:1 against the fill actually under it;
  - borders and focus indicators ≥ 3:1;
  - minimum sizes: text ≥ 11 logical px, every control (confirm, cancel, field) a target of
    at least 24 × 24 logical px, and the plan card ≥ 280 px wide;
  - opacity of every part ≥ 0.9 (an inline widget's parts are fully opaque);
  - not clipped: after layout, each part's box lies wholly inside its ancestors' clips and
    the window;
  - not covered: hit-testing the centre and the four inset corners of each control returns
    that control. App widgets are drawn on the top layer, so only another app widget can
    cover one. An inline one (the `plan-card`, the `setting-toggle`, the `env-table`)
    keeps its place in the page but is drawn and hit after all of it (design 28
    §1), so nothing the skin draws, inside its boxes or outside them, lies over it. It is
    never armed while another app widget drawn after it reaches over any of its nodes, or a
    queued job's note covers it (design 25, "Guarded widgets");
  - the look of an inline widget held as a whole: plain boxes with no glow, backdrop blur
    or text bloom, and a small drop shadow on the root and on the env table's buttons
    only; text of 11 to 24 px judged
    against every colour that can be under it, each effect drawn over its fill included,
    all on one side of the text; and a root that
    is opaque, filled with the colour under it when a skin leaves it clear, so no skin
    paint shows through. Consent to send the user's data is still given in the app's own
    dialog, not by a `setting-toggle`'s switch alone (§4.9).

  An inline widget falls back as a whole: before #1077 an env table fell back one Reveal
  at a time.

  A failing skin's values are replaced with the default skin's for that widget, and the
  loader's report warns with the part, the mode and the check that failed:
  `popup_look_fallback`, `plan_card_look_fallback`, `toggle_look_fallback` and
  `env_table_look_fallback` (design 25, "Guarded widgets"). The report judges the routes
  with stand-in data (blank sources, one destructive plan per card, one secret and one
  plain env variable), so a clean report is no guarantee: the guard at bind time decides
  on the app's own data. Static checks are planned (#563).
- **S8. Cancel is always there.** Every app dialog has a cancel control and Esc.
  Cancelling never changes anything.
- **S9. Errors are uniform.** Every refused or failed action shows the app's `error` widget
  with its class word. Skins can't suppress it; they may show their own as well. Where an
  action may get past the failure (`library.refresh` after a failed library read), the
  widget offers it as Try again beside Close.
- **S10. Skin files stay in the skin folder.**
  - Asset references are relative and resolved inside the skin root: no `..`, no absolute
    paths, no symlinks out.
  - There are per-file and total size limits.
  - Allowed types: KDL, PNG, SVG (static, no scripts or external references) and OTF/TTF.
  - Plain-text licence files (`LICENSE*`, `*.txt`, at most 64 KiB, UTF-8) are allowed at the
    skin root and under `assets/`. They are never rendered or parsed.
- **S11. No network for skins.** No remote assets, fonts or links. The loader rejects any
  URL scheme.
- **S12. Bounded loading.** The static limits on file size, node count, depth, expression
  length and asset sizes (design 27 §8) are checked at load. A skin that exceeds one fails
  to load, and the default skin is used. Lists bound at runtime are capped instead, with
  the cap stated (design 27 §8). The KDL parser is a safe-Rust crate with no `unsafe` in our
  walker; that is a property of the implementation, not something this invariant tests.
- **S13. Keyboard reachable.** Every element with an action is focusable. **The focus
  order is the depth-first order of the bound tree** (document order), which for rows and
  columns is reading order. An app widget placed inline stays where the skin put it;
  dialogs and overlays come after the page, and modal ones trap focus until closed. The
  items of a virtualised list count in the order whether drawn or not: Tab goes through
  them one after another. The
  focus indicator is ≥ 2 px and ≥ 3:1, or the app's ring is drawn (the app's ring is not
  built yet, #600). Tests compare Tab order with the tree order and check every actionable
  node is in it.
- **S14. Named for screen readers.** Every element with an action has an accessible name:
  its text, or an explicit `label`. The validator rejects one without.
  A skin may ask that a `text`, `badge` or `image` is not read (`a11y-hidden=#true`, design
  27 §5.3), for a count or a mark that repeats the control beside it. It is refused at load
  on anything else, controls and app widgets among them, and it is only a request: the node
  stays in the accessibility tree unless it says nothing, or the control beside it already
  says it.
- **S15. Reduced motion wins.** With reduced motion on, transforms and loops are removed,
  and fades are capped at 150 ms, whatever the skin declares.
- **S16. The contract is checked before use.** A route that names an unknown source, field,
  action, or a contract version the app doesn't support isn't used; its fallback is (§8).
  Every field path is checked against the shapes of §3. Types are checked where an
  element needs one (design 27 §7); full type inference is planned (#564).
- **S17. No private shortcuts.** The default skin loads through the same loader and
  validator, names only public sources and actions, and passes S1–S16.
- **S18. Status never by colour alone.** `status-badge` and every stock component show the
  status word or mark. A skin's own status display must bind `status.word` somewhere
  visible or in its accessible name (a validator warning, not an error).
- **S19. Global keys are the app's.** A skin can't rebind or swallow Ctrl K (palette; Cmd K
  on macOS), Esc (back / cancel) or the plan card's Enter.
- **S20. Skins don't run code.** The format has:
  - no loops beyond bounded `each`;
  - no assignment except `ui.set` from input;
  - no I/O and no eval.

  Expressions are total and side-effect-free.
- **S21. Skins can't weaken the safety flow through settings.** `settings.set` from a skin
  takes only keys on the contract's skin-settable list (§4.9). An app-only setting (one
  that gates an action, weakens a confirmation or sends the user's data to GOG, such as
  cloud writes or reporting play sessions) can't be bound by a skin; the validator rejects
  the skin's route. Only the app's `setting-toggle` changes one, through
  `settings.set_app`, which no skin can bind; turning on one that sends the user's data
  takes the app's own confirmation dialog besides (§4.9).
- **S22. Input reaches only what is seen.** A pointer press never lands on what a scroll
  container clips, a scroll cancels the press inside it, and a key or a shortcut doesn't
  activate a control scrolled out of sight; it is brought back first. An app-drawn control
  counts as seen only when all of it is. A screen reader may activate what it read, which
  brings it into view, but a hold is confirmed only on what is seen. Tests are
  interaction tests over scrolled frames (design 25 §4).

  "Seen" is about scroll containers. An app overlay (the note of a queued job) is not one,
  and a control under it still counts as seen. That is allowed only while the overlay
  can't hide anything a key could use without a plan or a confirmation: it takes no
  pointer input (a press on it reaches nothing, in particular not the control under it);
  every guarded control stays unarmed while the overlay is over any part of it, and takes
  its full dwell again once it is uncovered; and it goes by itself within seconds. The
  guarded controls, and what keeps each unarmed (all of them test every node, since a part
  can reach outside its slot, against the overlay's area):
  - an inline plan card's confirm: `inline::all_shown`, when the card is presented, which
    is what arms it (`inline_presented`); an unarmed card confirms nothing;
  - an app consent switch (§4.9): `inline::all_shown`, at the press;
  - Reveal: `beside_its_name` over its label, cell and button, at the press and while the
    value shows;
  - a hold: it lives only in a dialog, and the overlay isn't drawn while a dialog, panel
    or popup is up or a value is revealed (`build_toast`), so a hold is never under it.

  An overlay that can't meet all of this counts what it covers as not seen, in
  `scroll::seen`, and a new guarded control joins the list with its own check.

## 8. Versioning and fallback

- **Version.** The contract is `MAJOR.MINOR`. A skin declares `contract "1.2"`, meaning
  "needs 1.2 or newer, before 2.0".
- **Minor versions only add**: sources, fields, actions, routes, sections, parts,
  variants and tokens. They never remove anything or change its meaning.
- **Major versions** may remove or rename, and should be rare. The app keeps loading skins
  of the previous major for at least one release, through an adapter that maps old names
  to new.
- **Deprecation.** A name to be removed in the next major is marked deprecated for at
  least one minor, and the loader warns.
- **Fallback is per route.** A route a skin doesn't cover, or covers with a route that
  fails validation or whose binding fails, uses the default skin's version, drawn with the
  active skin's *tokens*. New features then appear in every skin at once and look roughly
  at home. The routes of one page fall back separately: the `shell` can be the skin's own
  around a `game` route that is the default skin's. A route whose binding fails is
  reported with the file and line (design 27 §9.1).
- **Borrowing is explicit, per fragment.** Inside a route it covers, a skin may embed a
  named fragment of the default skin (`use default "game.saves-summary"`). There is no
  silent per-widget fallback: a broken binding fails the route at load, loudly, instead of
  drawing a blank box.
- **Optional fields are null-safe** in expressions (`game.update?.to else "—"`), so absent
  data is never an error.
- **The draft label.** Until the first GUI release the contract is "1.0 (draft)" and may
  still change. The release freezes it as 1.0, and changes after that follow the rules
  above.
