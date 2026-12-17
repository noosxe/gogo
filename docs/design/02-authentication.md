# 02 — Authentication

Model: GOG Galaxy's public OAuth client — the same credentials every third-party GOG tool uses;
they are public (embedded in the Galaxy client itself and reproduced across all prior art in
docs/02/docs/08).

## 1. Constants

```
client_id     = 46899977096215655
client_secret = 9d85c43b1482497dbbce61f6e4aa173a433796eeae2ca8c5f6129f2dc4de46d9
redirect_uri  = https://embed.gog.com/on_login_success?origin=client
authorize     = https://auth.gog.com/auth
scope         = (empty — the Galaxy client requests no scoped subset)
```

The token exchange itself happens inside gog-warp (`get_token_with_code`); we never implement
the token endpoint call.

Both constants are public, not secrets (05 §6 untouched): they stay overridable via optional
`[auth] client_id` / `client_secret` config keys (05 §3, review C3) so a GOG-side rotation
doesn't require a binary update. Implementation note: gog-warp's `Core` pins its own
constants — if it can't take injected ones, vendor the two files we use (09 §4) or
hand-roll the exchange behind `Session`; decide at implementation time.

## 2. Login flow (`gogo login`)

As built: the authorize URL (`layout=client2`) and the reading of the pasted text are in
`gogo-core` (`auth::browser`), shared by the CLI and the GUI. A pasted address must be
`https://embed.gog.com/on_login_success` with a `code`; a bare code is also taken, and
anything else is refused without being quoted. `--code` is used as given. The CLI prints
the URL without opening a browser and asks once.

Login CSRF: GOG's flow has no `state` parameter, so gogo cannot tell that a pasted code
came from the sign-in it started. Someone who gets the user to paste their code signs gogo
in to their account; the user name shown after sign-in is what makes that visible.

1. Build the authorize URL (query-encoded):
   ```
   https://auth.gog.com/auth?client_id=46899977096215655
     &redirect_uri=https%3A%2F%2Fembed.gog.com%2Fon_login_success%3Forigin%3Dclient
     &response_type=code&layout=client&scope=
   ```
2. Print it and best-effort open the browser (`xdg-open` / `open` / `cmd /c start` via
   `std::process` — no extra crate; failure to open is fine, the URL is printed).
3. Prompt (dialoguer input): *"Paste the URL you were redirected to (it contains ?code=…)"*.
   The user logs in (2FA/CAPTCHA happen in the browser) and copies the address bar:
   `https://embed.gog.com/on_login_success?origin=client&code=<CODE>`
4. Parse with `url::Url`: require host `embed.gog.com`, path `/on_login_success`; extract
   `code`. Anything else → re-prompt (max 3 attempts) → `AuthError::LoginAborted` (exit 3).
5. `Session::login(code)` → gog-warp token exchange → tokens held in `Core`.
6. Fetch user data → print `username`, `user_id`, `country`, `preferredLanguage`.
7. Persist: `TokenStore::save(core.serialize_tokens(), user_id)`.

Non-interactive paths:

- `gogo login --code <code>` — paste the code directly (scripted setup, CI).
- `gogo login --print-url` — print URL, exit 0 (the operator opens it elsewhere).
- Already logged in → error unless `--force` (which overwrites the stored session).

## 3. Token storage — `TokenStore`

The persisted value is gog-warp's `serialize_tokens()` JSON blob (`HashMap<client_id, Token>`)
stored **verbatim** — gog-warp owns the format, we own the at-rest location.

```rust
#[async_trait::async_trait]        // (sync trait is fine; async only for keyring blockers)
pub trait TokenStore: Send + Sync {
    fn load(&self) -> Result<Option<String>, AuthError>;
    fn save(&self, blob: &str, user_id: Option<u64>) -> Result<(), AuthError>;
    fn clear(&self) -> Result<(), AuthError>;
}
```

Backends, selected by `auth.token_store`:

- **`keyring`** (default): service `"gogo"`, account = `user_id` or `"default"` before we know
  it. **No silent fallback** (review A6, decision by @noosxe): the config decides where tokens
  live, and that decision is honored exactly. If the platform secret service is unavailable
  (headless Linux without Secret Service), fail loudly — `AuthError::Store`, exit 3 — with
  the fix in the message: `gogo config set auth.token_store file`. `gogo login` probes the
  store *before* opening the browser, so a broken store can't waste a login. Switching
  `token_store` never migrates tokens: re-login on the new backend.
- **`file`**: `$XDG_STATE_HOME/gogo/tokens.json` (platform dirs per 06 §1) — tokens are
  machine-managed, non-portable state, not user-edited config; the XDG basedir spec lists
  credentials under state, and they sit next to `state.json`. Created `0600`;
  a folder gogo makes for it is `0700`. The folder is reached the way the state dir is (06 §2):
  walked once by component, the folder itself refused when group or others can write it, and
  the read, the lock, the temp file, the rename and the removal all go through that handle, never the path
  again. The folder is not chmod'ed: a `0755` one stays. A `tokens.json` that is a link (a dotfile
  manager's) is followed only when it can be trusted, as state.json is, and the save goes to its
  target. Unlike state.json, the file it leads to must also be the user's and sit in a folder that
  a real owner holds (the user or real root, never the overflow uid of a user namespace) and
  others can't change: private; sticky with the file the user's; or the user's own, group-writable
  only by their per-user group (its number is the user's, and it is their real primary group),
  with the file the user's. A dotfile-manager link into the Nix store is refused for a user other
  than root: the target file is root's. It is a secret, and someone who could change that folder
  could plant their own and have it used as the user's sign-in. The write
  is a temp file (new, `0600`, a name of its own) and a rename, so a file that was wider than 0600
  is replaced by a `0600` one, with a warning. The login flow checks the folder and a linked
  tokens.json (`probe`) before the browser opens, refusing what a save would refuse (including a
  missing folder that a save could not make), and makes, reads and writes nothing. Sign-out
  of a link empties its target through the checked handle, then removes the link: only when the link
  can be trusted (as above) and the target is a regular file of the user's with no other name.
  Otherwise the target is left, the link is still removed, and a warning says the tokens are still
  in the target (named in the warning). The emptying is a truncation, not an overwrite: a filesystem
  snapshot or a backup may still hold the old tokens. Sign-out also removes the user's own
  `.tokens.json.*.tmp` files a killed write left in the tokens folder (a killed save through a
  link leaves its temp file beside the target, which sign-out does not sweep).

In-memory handling: the blob and extracted tokens are kept in zeroize-on-drop newtypes; no
`Debug`/`Display` impls on anything token-bearing; JSON dumps of API types are produced from
structs that never include token fields.

`gogo logout` → `TokenStore::clear()` on the **configured** backend; `--all-stores` clears
both (defensive, e.g. after switching backends): a store that fails does not stop the
other, and the first failure is returned once both were tried. `--purge-state` also deletes
what gogo recorded and cached:

- `state.json`, the product cache (`products/`) and `verify-cache/` (06 §3);
- the user name kept for Comet, `<data root>/comet/username` (23 §2.1);
- the desktop app's cover pictures (25 §9). Only the pictures: whatever else is in that
  folder stays, as do the app's state and skins.

No symlink in the place of one of these is followed, and the caches are deleted through the
checked cache dir (06 §2): one that can't be trusted is left and reported. Games, downloads, saves, prefixes and
settings stay. Nothing is revoked at GOG. One that could not be deleted does not stop the
rest; the CLI names each (not its path) and exits 1, the exit class of a failed local
write (03 §5), and the desktop app reports it too.

As built, both halves are in `gogo-core` (`auth::sign_out`), shared with the desktop app.

## 4. Session lifecycle

- Every command that needs auth: `Session::restore(store)`. Failure → exit 3 with the hint
  *"not logged in — run `gogo login`"*. Commands that don't need auth (`config path`,
  `--help`, `login`, `--version`) work without a session.
- `bearer()` is called **per API request** (not cached by us — review B2): gog-warp caches
  the token and refreshes lazily inside `obtain_galaxy_token()` when `login_time +
  expires_in` has passed (live: `expires_in = 3600` exactly), so multi-hour runs refresh
  transparently. The 401 path below stays a safety net (clock skew, revocation).
- After any refresh, compare `serialize_tokens()` with the stored snapshot; changed → re-save.
  Live finding: the refresh_token does **not** rotate (docs/11), but this handles rotation
  should GOG change it.
- A refreshed token is written only while the store still holds **this account's** tokens:
  the stored blob is read again first (with the same 20 s bound as a restore) and its user
  id, the one of its Galaxy token, must be this session's; nothing is written if the store
  is empty, cannot be read, cannot be read as tokens, has no user id, or has another
  account's. A process that was signed in before a sign-out, or before another account
  signed in (a running game's helper, another command, the desktop app), so does not bring
  its tokens back. The ids are compared and never logged. A sign-in always writes.
- For the file store the read, the comparison and the write happen under an exclusive
  `flock` on `tokens.json.lock`, a file next to the tokens file (which is replaced by
  renaming, so it can't carry the lock itself); saving and clearing take the same lock, in
  the store, so the CLI and the desktop app both get it. The keyring has no such lock: its
  read, comparison and write are three steps, and another process can still get in between
  them. That stays best effort.
- 401 during an API call: refresh once, retry the call. Second 401 → `AuthError::Unauthorized`,
  exit 3, hint to re-login. No retry loops.
- Clock skew: gog-warp tracks expiry locally (`login_time + expires_in`); if the system clock
  jumps, a 401 triggers the refresh path anyway — self-correcting.

## 5. Security notes

- The pasted redirect URL contains a one-time code: never echoed at info level; debug logs
  redact `code=…` query values (07 §4).
- CDN URLs embed access tokens in their path (`/token=…~dirs=…/`): always redacted in logs and
  error messages; CDN URLs are never written to disk (sidecars carry offsets only — 04 §5).
- `tokens.json` is `0600`; keyring entries are namespaced under service `gogo`.
- The account's bearer token goes only to `https://` on `api.gog.com`, `embed.gog.com` or
  `content-system.gog.com`: whole host names (no `*.gog.com` rule), with no user, password or
  port in the address. An address can come from catalog data, the on-disk cache included, so
  every such request is built in `gog::trust`, which refuses anything else
  (`ApiError::UntrustedUrl`, naming the scheme and host only).
- A redirect of a request that began at one of those addresses is followed only to another of
  them. reqwest alone is not enough: it drops `Authorization` when a hop changes host and sends
  it again on a later hop that stays there. Every request gogo makes with the account token
  uses a client with this rule. The requests gog-warp itself makes use its client, to fixed
  GOG hosts, and are not covered. Cloud storage has its own client and follows no redirect
  (design 22).
- No telemetry, no crash reporting, no DNS-visible calls except GOG endpoints.
