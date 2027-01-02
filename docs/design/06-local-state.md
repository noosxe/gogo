# 06 — Local state

gogo keeps four classes of local data. Paths resolve via `dirs` (platform table per docs/06 §1).

## 1. Path map

| Class | Linux (XDG base dirs) | macOS (`~/Library`) | Contents |
|---|---|---|---|
| config | `$XDG_CONFIG_HOME/gogo`, else `~/.config/gogo` | `~/Library/Application Support/gogo` | `config.toml` (the only user-edited file) |
| state | `$XDG_STATE_HOME/gogo`, else `~/.local/state/gogo` | `~/Library/Application Support/gogo` | `state.json` (install records), `tokens.json` (file store), `playtime.json` (GOG's playtime per game, §3), `sessions.json` (play sessions, §3), `account-id` (the signed-in GOG user id, for the game launchers), `verify-cache/` |
| cache | `$XDG_CACHE_HOME/gogo`, else `~/.cache/gogo` | `~/Library/Caches/gogo` | `catalog-{locale}.json` |
| data | user-chosen `download.dir` (default under the XDG download dir, 05 §3) | same | `{Title}/setup_….exe`, `.part` + sidecars while running |
| data root (design 18 §6) | `$XDG_DATA_HOME/gogo`, else `~/.local/share/gogo` | `~/Library/Application Support/gogo` (the state dir) | `runtimes/`, `renderers/`, `games/<gogid>/` (prefixes, saves), `compat/` (L4), `snapshots/<gogid>/` (design 20 §4), `saves-aside/<gogid>/` |
| game library (design 18 §6.1), only when `library.dir` is set | user-chosen | same | `<library.dir>/<gogid>/`: a game's dir, as it would be under `games/`. `<data root>/game-locations/<gogid>` records where it is. `<data root>/game-moves/` holds a move's locks (`.lock` for the data root, `<gogid>.lock` for the game, which the launcher checks) and, while one runs or after it was interrupted, its journal; `<gogid>.rebuild.json` is the journal of a Mac rebuild (design 16 §6.1), `<gogid>.linux-rebuild.json` of a Linux one (design 18 §10.1) |
| logs | `$XDG_STATE_HOME/gogo/logs/<gogid>/` | `~/Library/Logs/gogo/<gogid>/` | per-game run logs (`launch.log`, `latest.log`) |
| GUI skins (design 25 §9) | `$XDG_DATA_HOME/gogo/skins/<name>/` | `~/Library/Application Support/gogo/skins/<name>/` | third-party skins, imported from a folder or zip |
| GUI state | `$XDG_STATE_HOME/gogo/gui/` | `~/Library/Application Support/gogo/gui/` | the active skin, per-skin UI state |
| GUI cache | `$XDG_CACHE_HOME/gogo/gui/` | `~/Library/Caches/gogo/gui/` | wgpu pipeline cache, decoded covers |

**Resolution rules (normative).** All paths resolve through the `dirs` crate, which implements
both standards: the XDG base-directory spec on Linux (`config_dir`, `cache_dir`, `state_dir`,
`data_dir` — env var first, well-known default second) and the macOS `~/Library` conventions
(`config_dir`/`data_dir` → Application Support, `cache_dir` → Caches, `download_dir` →
`~/Downloads`).

- `dirs::state_dir()` is **Linux-only** (the XDG state dir has no macOS counterpart) and
  returns `None` on macOS → fall back to `data_dir()`, i.e. state lives next to config in
  Application Support. Resolution: `state_dir().unwrap_or_else(data_dir)` + `/gogo`.
- The data root is `data_dir()` + `/gogo` (`state::data_root()`). On macOS that is the
  state dir above, so nothing moved there; on Linux it is the XDG data dir, not the state
  dir: prefixes hold saves and runtimes are large (design 18 §6, O7).
- **Windows is unsupported** (scope decision, README non-goals): no `%APPDATA%` /
  `%LOCALAPPDATA%` handling, no Windows-specific path logic anywhere.
- `GOGO_HOME` (env override) flattens config + state + cache + data root (and Linux logs,
  `$GOGO_HOME/logs/`) into a single directory —
  `config.toml`, tokens file, `state.json`, and the catalog cache sit side by side in
  `$GOGO_HOME/`. The GUI's rows become `$GOGO_HOME/skins/`, `$GOGO_HOME/gui/` and
  `$GOGO_HOME/gui-cache/`. Purpose: tests, portable/USB setups, containers. It never touches
  `download.dir` (data stays where the user chose it).

Locking (two levels, review B5): an advisory `fs4` lock `state.lock` guards each state.json
read-modify-write — held only for the short write window, taken briefly by readers too, so
`gogo list` never fails because a download is running. Download exclusivity is
per-destination: an flock on `{dest}.part` (created if absent). A second gogo process that
finds a destination locked **skips that file with a `Warn`** and continues the batch; it
exits 1 only if every planned target is locked.

## 2. Atomicity rules

Every state write: write `file.tmp` → `fsync` → `rename` over target → (best-effort) fsync
parent dir. A crash never leaves a truncated state.json; a stale `.tmp` is ignored/reaped on
next run. Same procedure for sidecars (04 §5). The caches have their own temp names and
folder rules (**Caches**, below).

For state.json the procedure has four more rules, all under the exclusive lock:

- The temp file is created new (`O_EXCL`), mode 0600 or, when state.json exists, its mode
  (a 0600 file stays 0600), and never through a link (`O_NOFOLLOW`). A leftover one is removed once
  (an unlink never follows a link) and the create retried once; a second failure is an error.
  `state.lock` is opened without truncating, never through a link, and without waiting: a link
  or a non-regular file there is refused with a message.
- **Links.** state.json is resolved once per read or save, under the lock, by walking the path
  itself one component at a time (`openat` with `O_NOFOLLOW`, `readlinkat`; at most 40 links; a
  relative target is relative to the link's directory), never by pathname. The read and the rename
  then go through a handle on the directory that holds the file, so a link or directory swapped
  meanwhile (the lock is advisory: it only keeps other gogo processes out) can't redirect either.
  A link, whether it is state.json itself or a directory part of a link's target, is followed
  **only when it is trusted**: it is owned by the user (or root, for `/home -> var/home`), and
  every directory holding a link is owned by the user or root and not group- or other-writable
  (the sticky bit does not count). The same holds for every directory a name is looked up in
  on the way to the next component, not only those holding a link: a chain through a shared
  directory is refused, so a directory moved into its place can't send the walk elsewhere.
  Two exceptions, for a plain directory or a link that is the user's or root's: a sticky
  directory of the user's or root's (`/tmp`) will do for a directory, since others can't move
  what isn't theirs; and a directory of the user's that only the user's own group can write
  will do for a directory or a link of the user's, when that group is a per-user one (its number
  is the user's, and it is the real primary group, so `newgrp` and a shared `users` group
  don't count): a umask of 002 makes every `~/.local` one, and a stow-linked
  `~/.local/state` has to keep working. Root, in a user namespace whose uid map isn't the
  identity (Flatpak, bubblewrap, the Nix build sandbox), is the overflow uid
  (`/proc/sys/kernel/overflowuid`, else 65534); on a normal host a real `nobody` is no one. In a namespace that uid also stands for every
  other user, so it is trusted only as the owner of a plain folder on the way (`/`, `/home`), never
  as the owner of a link, of an entry in a sticky folder, or of a sticky folder that counts as private
  (a `1755` folder owned by it can be anyone's, so only a folder without the sticky bit is). Inside a
  namespace an overflow-owned folder may belong to another user, who can then shuffle or rename the
  user's folders that already sit under it (contained: links, and the state dir itself, must be the
  user's). Adding someone to the user's
  per-user group trusts them as much as the user.
  Folders walked through are opened with `O_PATH` on Linux, so a 0711 one works. Otherwise state.json is refused like an
  unreadable one (reads too, so a refusal shows up at once, not at the first save): anyone who can
  create or rename names in such a directory could else point state.json at a file of the user's
  and have the next save replace it. The directory that holds the file itself is exempt: linking
  state.json into a shared directory hands its contents to whoever can write there. The message
  says to make the folder private (`chmod 700`) or replace the link with the file;
  `--reset-records` moves the link itself aside. A trusted link stays one: the temp file is
  `.<target>.gogo-tmp` beside the file it points to (a name nothing else uses, so a leftover's
  removal can't touch another file; never across devices) and the rename replaces the target.
  A link to nothing, to a non-regular file or in a loop is refused. The target's directory must
  be writable. The lock stays `state.lock` in the state dir, so two gogo processes that reach one
  target through different links don't exclude each other. The rename gives the target a new inode
  (hard links to it are not kept).
- **The state dir** (`GOGO_HOME`, or `XDG_STATE_HOME`/gogo, or the default) is reached the same
  way: its path is walked once per operation, component by component, from `/` (or the working
  directory, for a relative path), and the lock, the read, the temp file, the rename and the
  move aside all go through that one handle; so does the sign-out purge, which
  deletes state.json by name under the lock. A link on the way is followed only when trusted
  (the rules above), so a name someone else made in a shared parent (`/tmp/x/gogo -> ...`)
  can't point it at a folder of the user's. The same rules hold for the folder the state dir
  is a name in, and for any folder a missing state dir is made in (checked before it is
  made, so a refused walk leaves nothing behind). The folder at the end must be owned by the user and
  not group- or other-writable (0700, 0750 and 0755 are fine), else every command that touches
  the records refuses with `chmod 700 <path>` (a folder owned by someone else says so). `state.lock` is 0600 (a wider one of the user's is closed, with a warning that says to
  `chmod 700` the folder: a handle someone opened while it was wider stays valid, and only a folder
  closed to them keeps new ones out), since anyone who can open it can hold it. The state dir check
  doesn't refuse group and other *read* bits: a `0755` state dir is the default and stays fine. A missing
  state dir, and any missing parents, are made 0700 whatever the umask; one that exists is left
  as it is. A read that finds no state dir makes nothing.
- **Other files in private folders.** `tokens.json` (02 §3) and the desktop app's settings
  (`<state dir>/gui`: skin, mode, big screen, reduced motion) are reached by the same walk
  (`PrivateDir`: whole path once, same trust rules, same vet of the folder at the end), and each
  read, lock, write and removal goes by name through that handle. For a file that isn't
  state.json (tokens.json, a secret) the exemption of the file's folder is dropped: a file reached
  through a link must be the user's and its folder held by a real owner (the user or real root,
  never the overflow uid) and closed to others (or sticky, or the user's own with a per-user group that
  writes it, with the user's file), else
  it is refused. Their writes are a temp file
  `.<name>.<pid>-<n>-<random>.tmp` (the random part keeps another user from guessing every name in a shared folder; new, `0600`, `O_EXCL`, never through a link; a taken name is skipped, never
  removed, so another process's live temp is safe), fsync, rename through the handle, and a removal
  of the temp file when the write fails.
  A `tokens.json` of the user's that group or others can read is closed (`fchmod` on the open file, never by path,
  and not when the file has another name, a hard link) when it is read, and said once; where that can't be done it is said once and the file is still read. A folder
  at its name is refused with one message by load and save; sign-out unlinks a link to a folder (the target is never touched) and refuses only a real folder.
- **The remote config, the umu id and the Comet user name.** The same: `<cache>/remote-config/<id>.json`
  and `<cache>/umu-database.csv` (with its `.etag`) are read, written (a temp file and a rename, the
  copy dated by `write_atomic_with`, a 304 by `touch`) and removed by name in the checked cache folder, and
  `<data root>/comet/username` in the checked `comet` folder (walked like the state dir: a link to it is followed
  only when it is the user's own and the folder passes the vet; any other link, or a folder open to group or
  others, is refused, and sign-out reports it). A link at a file's name is never read or written through: a write replaces the
  link itself and sign-out unlinks it, its target is left. A folder that can't be trusted is no cache and no
  place to write: the lookup goes on without it (the umu id falls back as for a failed download).
- **Caches** (the product cache `products/`, `verify-cache/`, the builds listings `builds/<os>/`, the desktop app's covers). No
  I/O goes by pathname.
  - The cache dir (`GOGO_HOME/cache`, or `XDG_CACHE_HOME`/gogo, or the default; for covers
    under `GOGO_HOME`, `GOGO_HOME` itself) is walked from `/` by the state dir's rules: same
    trust in links and folders on the way, and the folder at the end the user's and not group-
    or other-writable. It holds no secrets, so read bits are fine.
  - **gogo closes a wide one itself.** A cache dir or cache subfolder of the user's that group
    or others can write has just those bits removed (0775 becomes 0755), with `fchmod` on
    the open, vetted handle, and is then used; a warning names it, once per process. A umask
    of 002 makes such folders. One that belongs to someone else, or where the `fchmod`
    fails, is refused: reads miss, with one warning, and writes fail with how to put it
    right. The state dir is never changed, also where it is a cache's parent (the covers'
    under `GOGO_HOME`): its rule above stands. When the cache path ends in a trusted link,
    the folder it points to (the user's) is the one that is tightened.
  - Each subfolder (`products`, `verify-cache`, `gui`, `gui-cache`) is opened through the
    parent's handle with `O_NOFOLLOW`, so a link in its place is refused, and is vetted and
    closed like the cache dir. Whoever can write in it can swap a file for one of their own,
    and what the cache says is acted on (a product entry holds the addresses a download is
    asked at). A new one is made 0700. A file that is read must also be the user's and not
    group- or other-writable (older versions made 0664 ones under a umask of 002), else it
    is a miss: it could have been planted or rewritten. It is not `chmod`ed, since a handle
    opened before stays; the next save replaces it with a 0600 one. A product entry that
    holds another product's id is a miss too, and so is a cached checksum document that
    names another file than its download record's. A name that is not a single path component (an id from the server
    with a `/` in it) is refused.
  - A refused folder is reported once per process, for reads and for writes. The sign-out
    purge gives the reason without a path, as for its other failures.
  - A write is the temp file `.<name>.<pid>-<n>-<random>.tmp` (new, `0600`, `O_EXCL`, `O_NOFOLLOW`; a
    taken name is skipped, never removed; a failed write removes it), fsync and a rename
    through the folder's handle. Temp files of killed writes are not swept; sign-out's purge
    takes them with the rest.
  - **Removing a tree** (the sign-out purge of `products/` and `verify-cache/`) goes through
    the handles too: a link or a file at the name, or anywhere below, is unlinked itself;
    folders are entered with `O_NOFOLLOW`, at most 64 deep and only on the filesystem the
    tree's top is on (a mount is left). One that fails does not stop the rest, and the first
    failure is reported. In the covers' folder only gogo's own plain files are removed.
- A save whose JSON is over the 64 MiB cap (§2a) is refused before anything is written.

### 2a. A state.json that can't be read

A missing state.json is an empty state. One that exists but can't be read — not valid JSON,
not a regular file (directory, FIFO, a link to nothing), larger than 64 MiB, an io error — is **an error, never
an empty state**: `State::load` and `State::update` share one reader, so they agree, and
`update` writes nothing over it. The file is opened without waiting (`O_NONBLOCK`), a symlink
to a regular file is followed, and the opened file must be regular and at most 64 MiB (a
pretty-printed record is about half a KiB, so the cap is over a hundred thousand records; the read
is bounded, so a huge file can't fill memory or hold the lock).

- CLI: a command that reads the records stops with the message (exit 1), which names the file,
  whether it builds its context before or after restoring the session. The CLI never moves it
  by itself.
- GUI: everything built from the records reports "The download records could not be read"
  (Try again re-reads); jobs already running keep their last good records.
- Recovery: fix or move the file by hand, or `gogo verify --rebuild --reset-records`, the only
  code that renames the file. It moves it only when it can't be read (a readable file is left,
  with "state.json reads fine; nothing moved", and the rebuild goes on): to
  `state.json.bad-<time>` under a name nothing has (the rename never replaces; a filesystem
  without such a rename refuses). The records then start fresh, rebuilt from the download dir.
- A download whose record is refused keeps its file. The record stays in memory for the run, so
  the file isn't fetched again, and is never written while the file can't be read. Each job says
  so once, however many of its records were refused: one `Warn`. Exit 1 then also means "files
  kept, records unsaved" (when no failed class is higher); the reason is shown once, by the bars'
  `Warn` on a terminal, by one stderr line otherwise. The GUI job ends done with a closing
  step marked failed that says so, and the next screen that reads the records shows the error.
  Records held only in memory are lost when a later `update` succeeds; `gogo verify --rebuild`
  adopts the files again.

## 3. Schemas

### `state.json`

```json
{
  "schema": 1,
  "user_id": 1234567,
  "records": [
    {
      "product_id": 1075439258,
      "dlc_id": null,
      "file_id": "en1installer0",
      "kind": "installer",
      "os": "windows",
      "language": "en",
      "title": "Hot Brass",
      "version": "2.2.2",
      "build": 85647,
      "md5": "<whole-file md5 from checksum XML>",
      "total_size": 724243232,
      "api_size_note": 723517440,
      "path": "/home/user/Downloads/gogo/Hot Brass/setup_hot_brass_2.2.2_(85647).exe",
      "checksum_ts": "2026-03-13 08:45:39",
      "chunks": 70,
      "downloaded_at": "2026-10-08T12:00:00Z"
    }
  ]
}
```

- Record identity: `(product_id, dlc_id, file_id)`. `build` is parsed from the filename
  `…_(<build>).exe` best-effort at download time (non-fatal on parse failure — review C7);
  primary change evidence is the checksum `timestamp` (`checksum_ts`).
- `verify-cache/{product_id}-{dlc_id|base}-{file_id}.xml` keeps the last checksum doc so
  `gogo verify` works offline; keyed like records — dlc id included (review A5);
  re-resolved from the API when missing. A saved doc starts with a note, `<!--gogo-cache
  {product_id}-{dlc_id|base}-{file_id}-->` (after the XML declaration when there is one), that
  ties it to the name it was saved under. The index behind `verify --rebuild` and `verify --path`
  takes only docs whose note is exactly their file name's: one without it (saved by an earlier
  gogo) or with another name's is a miss. `verify` of one record still reads a doc without the note,
  since it compares the doc's file name with the record's; a note with another name is a miss there too.

### `playtime.json`

```json
{ "user_id": 0, "games": { "1207658930": { "minutes": 185, "fetched": 1765000000 } } }
```

- GOG's playtime (`time_sum`, minutes) of each game whose page was opened, with when it was
  read (Unix seconds); a frontend shows it and asks again once it is an hour old. No token.
- The account's: `user_id` is the signed-in GOG user's, and a file of another account is
  ignored and replaced. Every sign-out and every sign-in (CLI and GUI, `login --force`
  too) deletes it, so it only ever holds the signed-in account's figures, and no file means
  no one is signed in. `apps --json` reads it as it is, without the token store (a
  keychain could prompt and hang the command).
- Written whole and atomically, `0600`, under a sibling `playtime.json.lock`; unreadable →
  treated as empty and rewritten.

### `sessions.json`

```json
{ "sessions": { "<gogid>/<run id>": { "gogid": 1207658930, "started": 1765000000,
  "secs": 3600, "account": 42, "account_inferred": false,
  "state": { "state": "sent" }, "clock": "mono",
  "send": { "minutes": 60, "carry_in": 12, "at": 1765003700 } } },
  "games": { "1207658930": { "offset": 4096, "file": [2049, 1835011] } },
  "marks": { "1207658930": { "file": [2049, 1835011], "offset": 2048 } },
  "carry": { "42/1207658930": 12 } }
```

- gogo's state of each play session a game launcher recorded (design 18 §7.3, on macOS
  design 16 §8), keyed by `<gogid>/<run id>`. A frontend reads the
  `<logs>/<gogid>/sessions` file of every set-up game (`<logs>` is `~/Library/Logs/gogo`
  on macOS) into it when it starts and after a game ends; a session is added once.
  A read changes a kept session only when reporting is off: a `pending` one becomes
  `skipped` (`reporting_off`).
- `games`: per game, where the last read left its file. `offset` is the byte before
  which every record is settled, and `file` the file it is of (device, inode); a read
  starts there, or at 0 when the file is another one or now shorter (a session already
  kept is never taken twice: keys). A line that fills a whole read with no end is
  passed over.
- `account` is the start record's, else the one signed in at the read
  (`account_inferred: true`); `null` when no one is signed in. When the token store
  doesn't answer, such a session waits for a later read.
- Whether a start's launcher still runs is asked of `/proc` on Linux and of `ps` on macOS.
- A start the game is still playing, or whose account isn't known yet, waits. A start
  whose launcher is gone, with no end, waits until its file has been still for 10 min,
  then is kept as `orphan`, counting nothing.
- The checks are plausibility checks, against clock trouble and crashes, not against a
  game writing its own records. A run of another game dir's install id (a copied dir)
  is passed over (so a changed install id leaves the older runs not yet read uncounted), and so is a session shorter than a minute (an early exit) or one
  ending more than 5 min ahead of the clock. Each read takes at most 4 MB and 50 000
  records of each game's file (the rest the next time). A line over 256 bytes is no
  record, and so is one whose run isn't `<hex install id|->-<digits>-<digits>`. A
  session file is opened without following a link, and only when it is a regular file
  of the user's that no one else can write (the launcher makes it `0600`; the logs dirs
  may be group-writable).
- `state` (`docs/24-gog-playtime.md` §8.3): `pending` (to be sent), `sending` (claimed for
  a report), `sent` (GOG took it, 201), `maybe_sent` (GOG may have taken it: never sent
  again), `skipped` with a `why`. `clock`: `mono` or `boot`, the launcher's clock
  (missing in a store from before reporting). Only a start record stamped `on` (the
  setting at the game's start, design 18 §7.3) and at or past its game's mark is
  `pending`.
- `send`, once a report was claimed: the `minutes` sent, the product's carry it took
  (`carry_in`), when it was claimed (`at`), its `holder` (`{pid, start, boot}`: the
  process start time from `/proc` and the boot's `boot_id`) while it is `sending`, and
  GOG's `status` when it rejected it. A `sending` session whose holder is gone, or of
  another boot, is settled as `maybe_sent`.
- `marks`: while reporting is on, each game's watermark (§8.4 of docs/24): the file it is
  of and the byte where reporting began. Only a start record at or past it is sent.
  Missing while reporting is off, and in a new store: the next read with reporting on
  marks where every file ends.
- `carry`: per `<account>/<gogid>`, the seconds no report took yet. A claim takes it,
  and an outcome that isn't `sent` or `maybe_sent` gives it back. A read with reporting
  off clears it, with the marks.
- A `pending` session of another account than the signed-in one is passed over and
  stays `pending` for that account; at its turn, one started over 30 days before becomes
  `too_late`.
- `why`: `reporting_off` (counts as played, never sent); also counting as played, never
  sent: `no_account` (the start record names none), `boot_clock` (timed by a clock that
  counts suspend), `too_late` (over 30 days old at its turn), `rejected` (GOG answered
  400 or another 4xx); and, counting nothing:
  `too_long` (over 24 h), `bad_clock` (no comparable end reading), `overlaps` (shares
  more than 2 s with a session of the same game that counts: two launchers of one game
  at once), `orphan`. A session this gogo can't read (a newer state) counts for the
  overlap.
- Written whole and atomically, `0600`, under a sibling `sessions.json.lock`, which a
  read holds throughout (a send only tries it, to claim and to settle, and never holds
  it during a report; a claim is written with the folder synced, and fails if it can't be),
  and never over 32 MB; a read adds no session past 32 MB less 256 KB, the room a send's
  changes need. What this gogo can't read (a newer one's
  sessions, fields and game entries) is written back as it was. A file that is too
  large (over 32 MB) or can't be parsed is moved to `sessions.json.bad`, and from then
  on nothing is read until that file is removed (`gogo linux-app doctor` says so). A
  read that fails (an I/O error) moves nothing: the next read tries again.
- To start again: look at the file, then remove it. A new store reads the launchers'
  files from their start and takes every session in them again, as `reporting_off`: it
  has no marks yet, so none of them is sent (D5).
- Clocks. The duration comes from the start's clock kind: `mono` (`CLOCK_MONOTONIC`, on
  macOS `CLOCK_UPTIME_RAW`) stops in suspend,
  `boot` doesn't, so a `boot` session left open across a suspend counts the time
  suspended. A wall clock that was ahead at a start, then set right, makes that session
  end ahead of the clock: it is not kept at that read, never counted twice.

### `account-id`

The signed-in GOG user id and a newline, `0600`, no token: the launchers put it in a play
session's start record. Written whenever a sign-in is loaded (a sign-in, the GUI's start,
a CLI command that uses the account), so a sign-in from before the note gets one too; a
sign-out removes it.

### `catalog-{locale}.json`

```json
{ "fetched_at": "2026-10-08T11:00:00Z", "products": { "1075439258": { …raw product JSON… } } }
```

- Products fetched in 50-id batches (`?ids=…`), stored raw (serde passthrough) — rendering and
  filtering happen over typed views built from it.
- Products are fetched for **game ids only** — DLC data arrives embedded in the parent's
  `expanded_dlcs` and is never cached as a separate product.
- **The library list is never cached** — `list`/`download` always fetch
  `getFilteredProducts` (live, paged, games only — review A1) so new purchases appear
  instantly; the per-product cache has TTL `state.catalog_ttl_hours` and `--refresh`
  bypasses it.
- Cache is disposable at any time; corruption → rebuild silently.

## 4. Update detection

The modern products API has no `updated` flag (live-corrected, docs/11). Detection compares
**local records vs catalog**:

```
cheap path (default):
  outdated(record) =
     catalog[record.product_id] entry (same kind/os/language/file_id, dlc) missing
     or entry.version != record.version

strict path (--strict, one checksum resolution per file):
  additionally compares checksum `timestamp` (primary) and build id when parseable (best-effort — review C7)
```

- `gogo update <games…>` (or `--all`) downloads the outdated installers of those games via
  the normal pipeline (04). Only installers with a record count, whatever their OS and
  language; one file's record stands for the whole installer. The new records keep the old
  `installed_at`, each in the same write, so an update, even one cut off, doesn't change
  which installer was downloaded last.
- Version comparison is exact string equality after trim (GOG versions are plain `x.y.z`);
  build-id comparison is integer. No semver gymnastics — a changed string = outdated.
- Missing catalog entry for an existing record (game removed from account) → flagged
  `obsolete` in `list`, never auto-deleted.

## 5. Multi-machine / backup notes

State is per-machine by design (paths differ). `gogo verify --rebuild` walks the download dir
and adopts existing verified files into records (fresh state or new machine with copied
files) — reuses the execute-stage "adopt" path (04 §2 rule 4).
