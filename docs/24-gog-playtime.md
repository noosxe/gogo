# 24 — GOG playtime: reading the figure and reporting play sessions (#1061)

**Research date:** 2026-12-10. **Method:** source reading of open-source GOG clients
(Heroic, Comet, Playnite's GOG library, Lutris, Minigalaxy, GOG's Galaxy integrations API),
GOG's Galaxy SDK reference, gog-warp at the pinned rev, and **five read-only live GET
calls** (three per-game reads, §2.1, and two tries of the stats page, both 403, §2.3) made
through gogo's own stored session (a throwaway probe built on `gogo-core`:
`Session::restore` → `bearer()` → GET). No POST, PUT or DELETE was sent and nothing on the
account changed. No token, user id or account value was printed. Every account-specific
value below is a placeholder. Behaviour is described in our own words; no code was taken.
The feature behind it is #964 (the game page's playtime field is always null).

## 0. Summary

| Question | Answer |
|---|---|
| Read one game's playtime | Three live calls. `GET https://gameplay.gog.com/games/<productId>/users/<userId>/sessions`, Galaxy Bearer token: **live-verified**. Body `{"time_sum": <int>}`, nothing else. A game never played gives `0`, not 404. `Cache-Control: no-cache, private`. §2.1 |
| Unit of `time_sum` | **Minutes**, confirmed against GOG's own display of the same game's hours (§2.2). Heroic reads it as minutes; Comet's use as SDK seconds is wrong or a different path |
| Bulk read (all games) | `www.gog.com/u/<username>/games/stats` (Playnite) has minutes and a last-session time, but the two live calls got **403**, one with the Bearer token and one with no auth: it needs website cookies. Not usable. §2.3 |
| Last played | Not in the per-game answer. gogo keeps its own (`last_launch`) |
| Report a session | `POST https://gameplay.gog.com/games/<productId>/users/<userId>/sessions`, Galaxy Bearer, JSON `{"session_date": <unix s of start>, "time": <whole minutes>}` → **201** (Heroic's code; **not live-tested**: a write). §3 |
| Start/end or duration | One POST after the game exits: the start time plus a duration. No session start call, no heartbeat |
| Per build or per product | Per **product id** (the URL). No build id anywhere |
| Offline, retries, double counting | Heroic queues failed posts and resends them later. Nothing in the request is an idempotency key, and no source shows the server dropping duplicates: **a resend of a post that did land counts twice**. gogo never resends a send that may have landed (D5). §3.2, §8.3 |
| Rate limits | None documented or seen |
| gog-warp | Has a `GOG_GAMEPLAY` domain constant that nothing uses. Its `gameplay` module only reads `goggame-*.info` files. **No playtime calls**: new calls live in gogo. §4 |
| Comet | Reads `time_sum` (by the game's own client) for the SDK's "time played". It **does not report sessions**: its "game session start" only sets up the overlay pipe. gogo reporting won't double up with it. §5 |
| Privacy | The report tells GOG which game ran, when it started and for how long. The read only fetches the user's own figure. Decided: reading on by default; reporting **opt-in**. §6, §8.9 |

## 1. What gogo has today

- `GameSummary.playtime` is always null in the GUI engine (`crates/gogo-gui/src/core/engine.rs`,
  the `"playtime"` field). The skins already format it as "N h played" and hide it when null.
  The fixture's 41 h hides the gap.
- `last_played` comes from the build's `last_launch`.
- A Linux game runs through `games/<gogid>/launch.sh` (design 18 §7) with **no gogo process
  alive**. The launcher writes one run log per run, with a `# started:` line in its header and
  a `# duration: <secs>s` footer, and keeps the newest `KEEP_RUNS=10`. So the run logs are not
  a durable session record: a session must be written somewhere that isn't pruned, and
  reported the next time gogo runs. macOS `.app` bundles have the same shape (Mac work
  deferred).
- gogo starts Comet beside Linux games that need the Galaxy SDK (design 23).

## 2. Reading the figure

### 2.1 Per game, Galaxy token (live-verified)

```
GET https://gameplay.gog.com/games/<productId>/users/<userId>/sessions
Authorization: Bearer <galaxy access token>
```

Live, 2026-12-10, three owned games:

```
200 OK
content-type: application/json
cache-control: no-cache, private

{"time_sum": <int>}
```

- The body has **only** `time_sum`: no session list (despite the path), no last-session time,
  no paging.
- A game never played returns `{"time_sum": 0}`, not 404. Unowned games weren't tried.
- `no-cache, private`: the figure is computed per request. No freshness lag was measured
  (that needs a report, §3).
- The token is the ordinary Galaxy-client token gogo already holds (`TokenProvider::bearer`);
  no other scope or exchange is needed. Unlike cloud saves (design 22 §2), no per-game token.
- Sources: Heroic `getGOGPlaytime`
  ([games.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/storeManagers/gog/games.ts#L1544-L1569)),
  which reads only `time_sum`. Heroic's UI
  ([hasPlaytime.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/frontend/hooks/hasPlaytime.ts#L16-L27)) raises its local total to
  the server figure when the server's is larger, and never lowers it.

### 2.2 The unit: minutes (confirmed)

| Evidence | Says | Weight |
|---|---|---|
| Heroic stores `totalPlayed` in minutes ([launcher.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/launcher.ts#L297-L301): `(end − start) / 1000 / 60`) and compares it to `time_sum` directly ([hasPlaytime.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/frontend/hooks/hasPlaytime.ts#L21-L27)) | minutes | supporting |
| The report's `time` field is minutes (§3), and the stats page gives minutes (§2.3) | minutes | supporting |
| Comet passes `time_sum` from the `/clients/<clientId>/…` variant straight into the SDK's `GetUserTimePlayedResponse` ([communication_service.rs](https://github.com/imLinguin/comet/blob/46c91529a07ab4d4ab0397429dc07d4f2f66431a/src/api/handlers/communication_service.rs#L996-L1045)). GOG's SDK reference: `IStats::GetUserTimePlayed` *reads the number of seconds played* ([IStats](https://docs.gog.com/galaxyapi/classgalaxy_1_1api_1_1IStats.html)) | seconds (if Comet is right, and if both paths share a unit) | against |
| The live value for a played game, compared with the hours gog.com shows for that game on the same account | minutes: the two agree only when `time_sum` is read as minutes | **decisive** |

The live comparison decides it: `time_sum` is **minutes**. It was read-only (gog.com's own
page), so no write test was needed. Comet's seconds reading is either a Comet bug or the
`/clients/…` path uses another unit (§9).

### 2.3 Bulk, website session (not usable)

`GET https://www.gog.com/u/<username>/games/stats?sort=recent_playtime&order=desc&page=<n>`
is what Playnite uses
([GogAccountClient.cs](https://github.com/JosefNemec/PlayniteExtensions/blob/886468f65724e6fd104f3a09847a17ba57cfb430/source/Libraries/GogLibrary/Services/GogAccountClient.cs#L67-L105)),
from a signed-in webview. Items carry `stats.<key>.playtime` (minutes; Playnite multiplies by
60) and `lastSession` (ISO time). Live: **403 with the Bearer token and 403 with no auth**, an
empty body both times. It needs gog.com cookies, which gogo doesn't have (design 02: browser
code paste only). gogo reads per game instead.

### 2.4 The game's own client (`/clients/…`)

`GET https://gameplay.gog.com/clients/<clientId>/users/<userId>/sessions` needs a token for the
game's own client (Comet exchanges one when the game identifies itself;
[sessions.rs](https://github.com/imLinguin/comet/blob/46c91529a07ab4d4ab0397429dc07d4f2f66431a/src/api/gog/sessions.rs)).
gogo has a game's client id and secret only from its `goggame-*.info` file or the build
manifest. Not tried live. The `/games/` path does the same job with the token gogo has. The
gogapidocs list the path with no detail
([galaxy.rst](https://github.com/Yepoleb/gogapidocs/blob/master/galaxy.rst)).

## 3. Reporting a session

### 3.1 The request (from Heroic's code; not live-tested)

```
POST https://gameplay.gog.com/games/<productId>/users/<userId>/sessions
Authorization: Bearer <galaxy access token>
Content-Type: application/json

{"session_date": <unix seconds, session start>, "time": <whole minutes played>}
```

- Success is **201**. Heroic ignores the body. No session id is known to come back.
- Heroic sends it once, after the game exits, and skips sessions under a minute
  (`updateGOGPlaytime`, [games.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/storeManagers/gog/games.ts#L1490-L1542);
  [library.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/storeManagers/gog/library.ts#L233-L263); the call after exit:
  [launcher.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/launcher.ts#L303-L308)).
  The payload matches Heroic issue
  [#1240](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/issues/1240).
- No start, stop or heartbeat call exists in any source. GOG's Galaxy 2.0 plugin API models
  playtime as minutes plus a last-played unix time
  ([types.py](https://github.com/gogcom/galaxy-integrations-python-api/blob/master/src/galaxy/api/types.py#L174-L184)).
- The Galaxy client's own traffic isn't public. Heroic's request is the only open evidence.

### 3.2 Offline, retries, double counting

- Heroic puts a session whose post fails (offline, or not 201) in a persistent per-user
  queue and resends the queue once it's back online (`syncQueuedPlaytime`,
  [library.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/storeManagers/gog/library.ts#L190-L231); started from
  [main.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/main.ts#L447-L448)). A failed resend stays queued.
- **Not idempotent as far as anyone shows.** No key, no session id. A post that timed out after
  the server stored it is counted again when resent. Heroic's queue has a path where an item is
  both posted and kept: when offline it queues the item again but still posts it
  ([library.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/storeManagers/gog/library.ts#L208-L217)).
- Whether GOG accepts an old `session_date` (a session reported days later) is not shown
  anywhere; Heroic assumes so.
- Whether GOG dedups the same `session_date` sent twice: unknown (§7).

So gogo can't make a resend safe, only avoid it: send each session once, mark it sent on
201, and treat a failure *after* the request was written (a timeout, a reset, a gateway
error) differently from one before it (connection refused, DNS): the first is `maybe-sent`
and is never resent (D5, §8.3).

### 3.3 What the server does with the minutes

Both sides are minutes, so a report presumably adds `time` to `time_sum`. Not checked live:
no write was sent (§7).

## 4. gog-warp

At the pinned rev (`26c9e671`):

- `constants::domains::GOG_GAMEPLAY = "https://gameplay.gog.com"` (and `GOG_PRESENCE`) are
  defined but not used.
- `gameplay::read_game_info` parses `goggame-*.info` (build id, client id, play tasks). No
  HTTP.
- `Core` covers tokens, owned products, the Galaxy library, user data and content-system
  builds/manifests. **No playtime or session calls.**

The fork takes bug fixes only, so both calls go in gogo-core next to the other GOG clients,
through gogo's `http()` client and `TokenProvider::bearer()`.

## 5. Comet

- `GET_USER_TIME_PLAYED_REQUEST`: Comet reads `/clients/<clientId>/users/<userId>/sessions`
  with the game's token ([sessions.rs](https://github.com/imLinguin/comet/blob/46c91529a07ab4d4ab0397429dc07d4f2f66431a/src/api/gog/sessions.rs)), stores `time_played` in
  its own database and serves the stored value when offline
  ([communication_service.rs](https://github.com/imLinguin/comet/blob/46c91529a07ab4d4ab0397429dc07d4f2f66431a/src/api/handlers/communication_service.rs#L996-L1045),
  [gameplay.rs](https://github.com/imLinguin/comet/blob/46c91529a07ab4d4ab0397429dc07d4f2f66431a/src/db/gameplay.rs#L656-L680)).
- `START_GAME_SESSION_REQUEST` only registers the overlay pipe; nothing goes to GOG
  ([communication_service.rs](https://github.com/imLinguin/comet/blob/46c91529a07ab4d4ab0397429dc07d4f2f66431a/src/api/handlers/communication_service.rs#L951-L994)). **Comet never reports a session.** Heroic reports from its own launcher code.
- So a gogo report doesn't double up with Comet. When the Galaxy client itself (Windows, or a
  Galaxy install in a prefix) also runs a game, it would report its own session. gogo doesn't
  run Galaxy.

## 6. Privacy

- **Read:** the user's own figure, with the token gogo already sends to GOG for the library.
  It tells GOG that gogo looked at a game's playtime, nothing more.
- **Report:** tells GOG that this account played this product, when it started (to the
  second) and for how many minutes. That the Galaxy client sends this by default, and that GOG
  shows playtime on the user's profile and to friends subject to the profile's privacy
  settings, is general knowledge of Galaxy and gog.com, not sourced or verified here. The
  stats page Playnite reads sits under the profile's path (`/u/<username>/…`, §2.3). Whether
  gogo-reported time appears on the profile is not verified, but it is the same counter.
- It also changes what GOG knows about play outside Galaxy: someone who chose gogo partly to
  play without a client watching may not expect it.
- Heroic offers `disablePlaytimeSync`: one switch for both directions
  ([launcher.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/launcher.ts#L303-L308), [main.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/main.ts#L1722-L1727)),
  which also stops Heroic's GOG presence posts to `presence.gog.com`
  ([presence.ts](https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher/blob/bdeb63e86df3c1e12b3d5b4c9c02412a7265e4a7/src/backend/storeManagers/gog/presence.ts#L26-L30)). It has no default
  in Heroic's config, so sync is on unless the user turns it off (from reading the code, not
  linked).
- **Decided:** read on by default (no new disclosure); report **opt-in**, one setting,
  offered once (or from the game page). A user who keeps it off still sees GOG's figure.

## 7. Write tests (not run)

The unit was settled without a write (§2.2), so none of these was approved or sent. They stay
here for whoever needs the answers later; each adds a permanent minute to a game's playtime on
the account (there is no delete call), and each needs explicit approval first.

- **W1 — acceptance and lag.** `POST …/games/<productId>/users/<userId>/sessions`
  `{"session_date": <now − 120>, "time": 1}`. Expect 201 and `+1` on the next read.
- **W2 — dedup.** The same body again. `+1` again means no dedup by `session_date`.
- **W3 — late report.** `session_date` a week back, `time: 1`: whether old sessions are
  accepted.

## 8. Design sketch for #964

### 8.1 Read

- `gogo-core`: `gog::gameplay::playtime(http, bearer, user_id, product_id) → Duration`
  (`time_sum` minutes, §2.2), next to `gog::library`. Errors in the existing `ApiError` taxonomy.
- Refresh: when a game page opens (one call), after a session is reported, and never as a
  library-wide sweep. Cache per product id in the state dir **with its fetch time**; show the
  cached value at once, refresh when older than ~1 h.
- Offline or error: keep the cached value; never show an error on the game page for it.

### 8.2 Display (D3)

"Played" = the cached GOG figure (minutes × 60) + the seconds of local play that GOG's figure
doesn't hold yet, per product:

- the durations of `pending` and `sending` sessions;
- the product's **carry** (§8.3): the seconds of `carried` sessions and the remainders of sent
  ones, which no send has taken yet;
- the minutes × 60 of `sent` and `maybe-sent` sessions not yet confirmed;
- the durations of `skipped` sessions that count (below).

Local play counts in seconds, GOG in whole minutes, so the shown total can drop by under a
minute when GOG's figure takes a session over. Nothing shows when no figure is known; a 0 from
GOG with nothing local shows nothing either.

| Session state | Counts toward "Played" |
|---|---|
| `pending` (not sent yet) | yes |
| `sending` (POST in flight) | yes, plus the carry it took |
| `carried` (under a minute; its seconds went into the carry) | through the carry, until a send takes the carry; from then its seconds are part of that send's minutes and follow the `sent` row |
| `sent` (201) | its minutes, until confirmed or 24 h after the 201, whichever comes first (below) |
| `maybe-sent` (outcome unknown) | as `sent`, timed from the attempt |
| `skipped`, for any cause that is about sending (reporting off, D2; past the late cut-off, §8.6; 400 or another 4xx) | yes, always: the play happened and GOG never got it |
| `skipped`, failed a sanity check (over 24 h, a future `session_date`, §8.6) | no: the record isn't trusted |
| `skipped`, another GOG account (§8.7) | no |

**Confirming a send.** Per product, gogo keeps the unconfirmed sends in send order and the GOG
figure `B` cached at the first of them. A fetch taken after the k-th send confirms sends 1…k
once it is at least `B` + the minutes of sends 1…k, so back-to-back sends don't confirm each
other early. This rule keeps a session from showing twice, once locally and once in GOG's
figure. Play reported from another machine meanwhile raises GOG's figure too, and can confirm
a send early, so the total shows a little low for a while. A slow GOG update can show a session
twice, at most until the 24 h TTL.

GOG gives only a total, so the rule can't tell two cases apart:

- A `maybe-sent` send that never reached GOG blocks the confirmation of later sends of that
  game: its minutes never show up in the figure, so they show twice until their own 24 h expiry.
- A send made while the game's figure was unknown is confirmed by any later figure. If it was
  `maybe-sent` and never landed, its minutes drop out of "Played".

### 8.3 Report

- When reporting is on: oldest first, one POST each, at the start of a gogo command after a
  session (CLI) and on GUI start or game exit (GUI).
- **Claim before sending.** A session goes `pending → sending` in gogo's state (written and
  flushed to disk) before the POST, under the state lock, so the GUI and the CLI can't both claim it.
  The claim records its holder (pid and process start time, as the launcher already does for
  Comet). A `sending` session found later is a crashed send → `maybe-sent` **only when its
  holder is dead**; a live holder's claim is left alone, so a CLI started during the GUI's POST
  doesn't touch it. (Holding the state lock across the POST would also work, but would block
  every other state write for up to the request timeout.)
- **Send state is per machine.** It lives in gogo's local state dir and is never synced, so a
  claim's holder is always a process on the same machine and checking it is meaningful.
- Outcomes (**D5**: a send that may have landed is never resent):

| Outcome | New state |
|---|---|
| 201 | `sent` |
| connect error before the request was written (refused, DNS, TLS handshake) | `pending`: safe to retry |
| 429, 408 | `pending`, retried at a later run (the server says it didn't take it) |
| 401 | refresh the token once and resend; still 401 → `pending` (sign-in needed) |
| 403 | `pending`: the POST's scope is still open (§9), so a 403 may be gogo's token, not the session |
| 400 | `skipped` (rejected): the session is dropped, never resent |
| other 4xx | `skipped` with the status |
| 500, 502, 503, 504, any timeout, a reset after the request was written | `maybe-sent`, never resent |
| any other status (200, 204, 3xx, other 5xx) | `maybe-sent`, never resent |

A 500 goes with the gateway errors: the server may fail after it stored the session (in a
later step of the same request), so a 500 doesn't prove the session wasn't taken. A connect
timeout happens before the request is written and could safely be `pending`, but HTTP clients
don't always tell the timeout kinds apart reliably, so the design keeps **every** timeout
`maybe-sent`, on the safe side of D5.

- `time` = `floor((duration + carry) / 60)`, where `carry` is the product's seconds left over
  from earlier reported sessions, kept per product in state; the new remainder becomes the
  carry. Without the carry every session undercounts by up to 59 s. A session whose duration
  plus the carry is under a minute is not sent: its seconds join the carry and it becomes
  `carried`.
- The carry is taken when the session is claimed. An outcome that leaves the session `pending`
  **restores the old carry**; `sent` and `maybe-sent` keep it consumed (its seconds may be in
  GOG's figure).

### 8.4 Turning reporting on and off (D2), without clocks

- While reporting is off, gogo ingests every new session as `skipped` (reporting off).
- When reporting is turned on, gogo records a **watermark** per game: the byte offset of the
  end of the session file at that moment (the file is append-only, so an offset never moves).
  Sessions before it are ingested as `skipped` (reporting off) whenever ingest runs, signed in
  or not; only sessions after it can be sent. No timestamps are compared, so a wrong clock
  can't leak old sessions.
- Turning reporting off leaves `pending` sessions alone; they become `skipped` if reporting is
  still off at the next send attempt.

**As built: reporting (#964).** `[gameplay] report_sessions` (design 05) turns it on.

- *The stamp.* The setting at a game's start decides: the launcher (21) asks gogo
  (`gogo __reporting`, which reads the config only, from `GOGO_CONFIG` or the default
  path, never a command's `--config`) and writes `on`, `off` or `-` on the
  start record (design 18 §7.3). Only a start stamped `on` is ever sent; `off`, `-` and
  a record from an older launcher never are. So a session started while reporting was
  off is never sent, even when it was turned on again before any read.
- *Watermarks.* The watermark is taken at the first read of the sessions with reporting
  on, not when the setting changes: that read marks where each game's file ends (the
  file's device and inode, and its length); a game with no file then is marked at the
  start of its first one. Only a start record at or past its game's mark (and stamped
  `on`) is sent. A failed listing of the logs dir marks nothing, so the next read
  marks. A file that is not the one marked (replaced, restored) is marked again where
  it ends. Turning reporting off takes effect at the next read (the GUI's, or a CLI
  command that loads the account, which reads with reporting off too): it drops the
  marks and the carry, and every `pending` session becomes `skipped` (reporting off),
  so nothing recorded before is sent later. A new store has no marks, so a store rebuilt after
  it was moved aside (design 06 §3) never sends what the files held before (D5).
- *Who is sent.* Past the mark, a session whose start record names no account is
  `skipped` (`no_account`), and one timed by `boot` (the clock that counts suspend) is
  `skipped` (`boot_clock`); both count as played. The rest are `pending`. One of
  another account than the signed-in one stays `pending` and is passed over, for when
  that account signs in; one started over 30 days before is `skipped` (`too_late`) at
  its turn. The `carried` state of §8.3 never comes up: a kept session is a minute at
  least.
- *A pass.* A CLI command that loads the account reads the sessions, then sends in a
  pass, oldest first, one report at a time, once per process. Each report may take 20 s,
  connecting included (gogo's HTTP client has no timeout of its own), and a timeout is
  `maybe-sent`. The CLI gives a pass 30 s: a report starts only if its 20 s fit in what
  is left (the 401 retry too), else the session stays `pending`. Getting the token
  (maybe refreshing it) may take 10 s and counts in the 30 s: the time is checked after
  it, and again after the claim, where a report that no longer fits leaves the session
  `pending` with its carry given back. The whole pass, reading included, is cut off a
  little after that; a report cut off there may count as `maybe-sent`. The GUI sends in
  the same way at its start, after a game exits and when its Settings switch turns
  reporting on, one pass at a time, cut off after 2 minutes (its claim then `maybe-sent`
  at once), then reads the figure of each game sent again (design 25, "As built: GOG's
  playtime"). A sign-out, another sign-in or reporting turned off starts no further
  report in a pass under way.
- *Claims.* The claim, the carry and the outcome are as above. The claim is written
  with its folder synced; if that fails, nothing is sent, and a claim written but not
  synced is taken back to `pending` if it can be. A send only tries the store's
  lock: if a read or another sender holds it, the pass ends and the sessions wait. A
  product with a live claim is left for a later pass, so only one sender takes a
  product's carry at a time. The holder is the pid, its start time from `/proc` and the
  boot's `boot_id`: a claim of another boot is a dead one. Nothing is sent where `/proc`
  can't be read (macOS).
- *Outcomes, as built.* A 403 or 408 leaves the session `pending` and passes over the
  rest of that product for the pass; other products go on. A 429, a 401 with no new
  token, a connect error and anything that may have landed (`maybe-sent`) end the pass.
  A rejected report (other 4xx) is `skipped` and gives its carry back; it doesn't end
  the pass. A report is counted (sent, maybe sent, rejected) as GOG answered, even when
  writing its outcome fails.
- *401.* gogo can't force a token refresh, so "refresh once" asks for the token again:
  only when that gives another one is the report made once more.
- *Redirects.* A followed redirect (same host) gives another address's answer: only a
  201 is taken at its word; anything else after a redirect is `maybe-sent`.
- *Shown.* "Played" is §8.2's sum: GOG's figure, plus the local sessions it doesn't hold
  yet, also while reporting is off. The base B of "Confirming a send" is the figure asked
  for last before the first unconfirmed send, kept per game in `sessions.json`. "After the
  k-th send" is by when the fetch was asked for and when the send's report ended, in
  milliseconds, so a fetch made while a report went (from its claim to its end) confirms
  nothing and is never a base. The carry (under a minute) is left
  out.
- *Setting.* The GUI's Settings page has the switch "Report play sessions to GOG"
  (hint: "Off: GOG's total still shows here; sessions played while this is off are never
  sent."), an app-only setting (design 26 §4.9) no skin can bind. Turning it on asks first,
  in the app's own dialog ("Report play sessions to GOG?", Cancel the default, Turn on);
  turning it off doesn't.
- *Room.* A read of the sessions leaves 256 KB of the store's 32 MB unused, so a send's
  state changes are always written.

### 8.5 Record sessions locally

- `launch.sh` and the Mac launcher append to a per-game session file outside the run
  logs. The file is **never pruned or rewritten** by anyone: a line is a few dozen bytes, and
  years of play stay small.
- **One record per line, one write.** Each record is a single `\n`-terminated line written
  with one `write` (one `printf` to an `O_APPEND` file). gogo ignores an unterminated last
  line (a torn write) and reads it again next time.
- **A start record** at launch and an **end record** at exit, both with the run id; the start
  record also names the launcher's pid and process start time. A start with no end whose
  launcher is still alive is a game being played: nothing is counted until it ends. One whose
  launcher is gone (it crashed, power loss) is a visible orphan: gogo counts nothing for it and
  can say so, instead of the session vanishing.
- gogo keeps its own per-session state (§8.3) in its state dir, keyed by run id, never in the
  session file.
- A session is recorded only when the game ran (the condition `GOGO_LAUNCHER_STARTED` already
  uses), not for one-offs or refused launches. A game whose stub exits early (a launcher exe
  that hands off to another process the launcher doesn't wait for) under-measures, like the
  run log's duration today.

**As built (launcher 20).** The session file is `logs/<gogid>/sessions` and its records
are in design 18 §7.3; gogo's state of each session is `sessions.json` (design 06 §3). The
GUI reads the files when it starts and after a game ends.
**On macOS (launcher 2, #1065)** the file is `~/Library/Logs/gogo/<gogid>/sessions`, with the
same records (design 16 §8). A Mac app has to be rebuilt to record: it keeps the launcher it
was built with. gogo sends none of these sessions (#1200): they count as played on this
machine only.
The checks on a session (design 06 §3) are plausibility checks against clock trouble
and crashes: a session shorter than a minute isn't kept, and one over 24 h, with clocks
that can't be compared, or overlapping one of the same game counts nothing.

### 8.6 Clocks

- `session_date` is the **wall clock** (Unix seconds, UTC) at the start record: it is what GOG
  receives.
- The duration comes from a **monotonic clock that stops in suspend** (Linux
  `CLOCK_MONOTONIC`; macOS `CLOCK_UPTIME_RAW`, since `CLOCK_MONOTONIC` goes on there), so a laptop suspended overnight with the game open doesn't log 8 h. The
  run log's duration today uses bash `$SECONDS`, which follows the wall clock, so the session
  line needs its own source; which helper `launch.sh` uses is an implementation choice.
- **Sanity checks** at ingest, each → `skipped` with a reason, not counted (§8.2): a duration
  over 24 h (cap absurd values rather than send them), or a `session_date` more than a few
  minutes in the future.
- **Late cut-off**, separate from the sanity checks: a session older than e.g. 30 days when
  gogo would send it is `skipped` (too late) but still counts locally, since the play is real
  and only GOG's acceptance of late sessions is unknown (§9).

### 8.7 Identity

- The run id is `<install id>-<start>-<pid>`. The install id is a random id written into the
  game dir at setup, so a copied or restored game dir that brings its session file along
  doesn't report the same sessions again from another install.
- **Account at launch.** gogo writes the signed-in GOG user id (not a token) to a small file in
  its state dir at sign-in, and removes it at sign-out; the launcher copies it into the start
  record. So a session belongs to the account that was signed in when the game started, and
  switching accounts between play and ingest doesn't move it. A start record without one (no
  one signed in, or a launcher from before this change) is attributed at ingest to the account
  signed in then; for those, and only those, a switch between play and ingest attributes the
  session to the new account.
- A session whose account isn't the one signed in at send time is `skipped` (another account).
- **Waiting for an account.** Only sessions that could be sent wait: a sendable session with no
  account in its start record isn't ingested while no one is signed in. Sessions before the
  watermark, or recorded while reporting was off, are ingested as `skipped` at once.
- Two machines playing the same game at once just add up on GOG's side: each reports its own
  sessions, which is the right total.

### 8.8 Setting and crates

- `[gameplay] report_sessions = false` (opt-in, D1), `read_playtime = true`, in the config
  (design 05), with a CLI `gogo config set` path and a GUI toggle. The app offers the toggle
  only where sessions can be sent (Linux): on macOS it is hidden until noosxe/gogo#1200, and
  the key stays valid.
- New code: `gogo-core::gog::gameplay` (both calls), `gogo-core::state` (sessions, carry,
  cached figures), the launcher template (session file), and the GUI engine filling
  `playtime`. A CLI line in `gogo info <game>` is optional. No gog-warp change.
- Tests: mock-server fixtures for the read (`{"time_sum":0}`, a number, 401, 5xx) and the
  report outcomes table, the state machine (claim, crash recovery, watermark), torn and
  orphan lines, and the launcher's session lines.

### 8.9 Decisions (2026-12-10)

- **D1** — reading GOG's figure is on by default; reporting sessions is **opt-in**.
- **D2** — sessions played while reporting was off are **never sent later**.
- **D3** — "Played" shows **GOG's total plus local sessions not yet sent** (§8.2).
- **D4** — the unit is settled by the read-only comparison (§2.2); write tests W1–W3 are not
  run.
- **D5** — a send that may have landed (`maybe-sent`) is **never resent**: losing a session's
  minutes is preferred to counting them twice.

## 9. Open questions

- **Dedup:** whether GOG drops a second report with the same `session_date` (W2, not run).
  D5 holds either way; a yes would let gogo resend `maybe-sent` sessions.
- **Late sessions:** whether GOG accepts an old `session_date` (W3, not run).
- **Bounds:** whether GOG rejects a future `session_date` or an oversized `time`.
- **Lag:** how long after a 201 the next read shows the new figure (§8.2's 24 h is a guess).
- **POST auth:** whether the Galaxy token's `client` scope is enough for the report, as
  Heroic's use suggests, or some accounts need more.
- **Builds:** whether the per-product figure includes sessions that Galaxy reported for other
  builds or platforms of the same product (the URL has no build, so presumably yes).
- Whether `/clients/…` uses seconds, as Comet assumes, or minutes like `/games/…`.
- Rate limits (none seen; gogo's call volume is a handful per session).
- Whether gogo-reported time shows on the gog.com profile like Galaxy's.
- How the Galaxy client itself reports (closed source); Heroic's request is the only evidence.
