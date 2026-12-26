//! The shell that writes a session's records, the same in both launchers (design 16 §8,
//! design 18 §7.3).

/// `first_word`, `session_start` and `session_end`, put into a launcher where its template
/// says `@SESSION_RECORDS@`. Plain bash 3.2, what macOS ships. The launcher has:
///
/// - `log`, `clock_now` (`<kind>:<secs>`, or `-`; a kind asks for that one) and
///   `reporting_now` (`on`, `off` or `-`);
/// - `SESSIONS` (the file), `SESSION` and `SESSION_CLOCK` (empty), `ME_START` (its start
///   time, one word);
/// - `HERE` (the game dir, for the install id), `STATE_DIR` (for the account note) and
///   `ONE_OFF` (not empty: nothing is recorded).
pub(crate) const RECORDS_SH: &str = r##"# The first word of the regular file $1 when it matches the regex $2 and the
# file is at most 64 bytes, else -. A FIFO or a device there can't hold the
# launch up: only a regular file is opened, and only 65 bytes are read.
first_word() {
    local raw="" w=""
    if [ -f "$1" ] && [ ! -L "$1" ]; then
        raw="$(head -c 65 -- "$1" 2>/dev/null)"
    fi
    if [ "${#raw}" -le 64 ]; then IFS=' ' read -r w _ <<<"$raw"; fi
    if [[ $w =~ $2 ]]; then printf '%s' "$w"; else printf -- '-'; fi
}
# The game is about to run. Not for a one-off: it plays nothing. Each record starts
# on a new line, so one after a torn line is read whole (gogo skips empty lines).
session_start() {
    [ -z "$ONE_OFF" ] || return 0
    local id account wall clock report
    id="$(first_word "$HERE/.install-id" '^[0-9a-f]+$')"
    account="$(first_word "$STATE_DIR/account-id" '^[0-9]+$')"
    # Asked first, so the time it takes isn't played time.
    report="$(reporting_now)"
    wall="$(date +%s)"
    clock="$(clock_now)"
    if [ "$clock" = - ]; then log "no clock: this run is not recorded"; return 0; fi
    local run="$id-$wall-$$"
    # Made the user's alone: gogo doesn't read a file others can write.
    (umask 077 && : 2>/dev/null >>"$SESSIONS")
    if printf '\nS %s %s %s %s %s %s %s\n' "$run" "$wall" "$$" "${ME_START:--}" "$account" \
        "$clock" "$report" 2>/dev/null >>"$SESSIONS"; then
        SESSION="$run" SESSION_CLOCK="${clock%%:*}"
    else
        log "could not write $SESSIONS"
    fi
}
# The game ended (E), or never ran (X). Once: a later call does nothing.
session_end() {
    [ -n "$SESSION" ] || return 0
    if [ "$1" = X ]; then
        printf '\nX %s\n' "$SESSION" 2>/dev/null >>"$SESSIONS"
    else
        printf '\nE %s %s\n' "$SESSION" "$(clock_now "$SESSION_CLOCK")" 2>/dev/null >>"$SESSIONS"
    fi
    SESSION=""
}
"##;
