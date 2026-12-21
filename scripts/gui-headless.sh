#!/usr/bin/env bash
# Run the desktop GUI in a headless compositor, never on the host display
# (design 24 §5). Linux only. It has no sound path (`env -i`, no sound sockets;
# the self-test pins that, #1056). Run it inside the dev shell, which provides the
# libraries the application loads:
#
#   cargo build -p gogo-gui --features fixture   (without it there is no --fixture)
#   nix develop .#lavapipe -c scripts/gui-headless.sh run -- target/debug/gogo-gui --fixture
#   nix develop -c scripts/gui-headless.sh self-test
#   nix develop .#lavapipe -c scripts/gui-headless.sh ci -- target/debug/gogo-gui
#
# run [options] -- COMMAND [ARG...]
#   starts sway (headless, software rendering) in a sandbox, starts COMMAND in
#   it, waits for its first frame, takes a screenshot and stops everything.
#     --renderer auto|gpu|cpu  GOGO_GUI_RENDERER for the application (auto).
#                              gpu needs the .#lavapipe shell (software Vulkan)
#     --no-vulkan              give the application no Vulkan driver at all
#     --size WxH               the output, which the window fills (1280x800)
#     --ready TEXT             the first frame is on screen once COMMAND printed
#                              TEXT ("gui: frame presented"; "" = by sight only)
#     --timeout SECS           the whole run (120)
#     --name NAME              names the output folder
#     --skin NAME              draws with the built-in skin NAME (gogo-gui's --skin):
#                              default, instrument or slab. The skin's name goes in
#                              the output folder's name and before each screenshot's
#                              (slab-1-start.png). Not for reload, inspect, idle,
#                              import and builtins, which work on the Default skin
#
# reload [options] -- GOGO_GUI
#   the hot-reload check: starts GOGO_GUI on fictional data over a copy of the
#   built-in skin, edits the copy, breaks it and mends it, with a screenshot of
#   each (1-start, 2-edited, 3-broken, 4-mended). The application must say it reloaded
#   (the "gui: skin reloaded" or "reload failed" line) within RELOAD_EVENT_MS of the
#   file being written, and the change or the error must be on screen within RELOAD_MS
#   of that line; both times are printed. Both bounds leave a wide margin over
#   the worst time CI printed. Takes run's options.
#
# input [options] -- GOGO_GUI
#   the input check: starts GOGO_GUI on fictional data, clicks a tab and a
#   navigation entry with a virtual pointer, scrolls that page with the wheel and
#   back, goes back with Esc and moves focus with Tab, then answers a dialog by
#   typing into it and confirms the plan card that follows with Enter. Then the
#   command palette: Ctrl K, a search, Enter, and Esc. A screenshot of each
#   (1-start, 2-tab, 3-route, 3-scrolled, 3-top, 4-back, 5-focus, 6-snapshots,
#   7-prompt, 8-typed, 9-card, 10-done, 11-palette, 12-search, 13-chosen,
#   14-again, 15-closed). Then it works the compact top bar's More menu by
#   keyboard in a 640x400 window (16-compact, 17-more, 18-closed).
#   Takes run's options.
#
# idle [options] -- GOGO_GUI
#   the idle check: starts GOGO_GUI on fictional data and counts the frames it
#   presents while nothing changes (left alone, the pointer moving over controls,
#   the command palette open): there must be none. A click and Ctrl K show that
#   the count does move. Takes run's options; "nothing" is a point of the default
#   skin at the default size.
#
# inspect [options] -- GOGO_GUI
#   the inspector check: starts GOGO_GUI on fictional data with --dev on a copy of
#   the built-in skin, opens the inspector with F12, picks the game's title with the
#   virtual pointer, closes it (the page is as it was), opens it again and edits the
#   skin. No frames while nothing changes or the pointer stays on one node; a pick
#   goes nowhere. A screenshot of each (1-start, 2-open, 3-picking, 4-hover,
#   5-selected, 6-closed, 7-open, 8-edited). Takes run's options; "nothing" is a
#   point of the default skin at the default size.
#
# import [options] -- GOGO_GUI
#   the skin import check: starts GOGO_GUI on fictional data with a scratch
#   GOGO_HOME, imports a zip that tries to leave the skin folder (refused, nothing
#   installed) and then a good one through the command palette, uses it, restarts
#   (the choice is kept) and goes back to the default skin from the palette. A
#   screenshot of each (1-start, 3-refused, 4-card, 5-installed, 6-used,
#   7-restarted, 8-default). Takes run's options.
#
# builtins [options] -- GOGO_GUI
#   the built-in skins check: starts GOGO_GUI on fictional data with a scratch
#   GOGO_HOME, chooses each other built-in skin with its settings button on the
#   Default skin's settings page, restarts (the choice is kept) and goes back to
#   the default skin from the palette. A screenshot of each (<name>-1-settings,
#   <name>-2-chosen, <name>-3-restarted, <name>-5-palette, <name>-6-typed,
#   <name>-4-default). Takes run's options.
#
# scale [options] -- GOGO_GUI
#   the big-screen check: starts GOGO_GUI on fictional data with a scratch
#   GOGO_HOME, without and with --big-screen, clicks a control of the larger
#   layout and turns big screen off with its toggle. Then the same on an
#   output of scale 2, and in a 640x400 window, which big screen leaves as it is.
#   A screenshot of each (1-start, 2-big, 3-library, 4-settings, 5-off,
#   6-hidpi, 7-hidpi-library, 8-small, 9-small-big). Takes run's options.
#
# compact [options] -- GOGO_GUI
#   the small-window check: starts GOGO_GUI on fictional data in a 640x400 window
#   and then in big screen. Without scrolling, the game page has Play, and the
#   library has the More menu, Refresh, a game's title and, as a list, that game's
#   Details. A screenshot of each (1-game, 2-library, 3-list, and 4 to 6 the same
#   in big screen). Takes run's options; it sets its own sizes, whatever --size says.
#
# mode [options] -- GOGO_GUI
#   the mode check: starts GOGO_GUI on fictional data with a scratch GOGO_HOME,
#   chooses the mode the skin doesn't start in from the command palette, restarts (the
#   choice is kept), draws one run in the first mode with --mode, and follows the
#   desktop again from the palette. A screenshot of each (1-start, 2-light or 2-dark,
#   3-restarted, 4-once, 5-system). Takes run's options.
#
# env [options] -- GOGO_GUI
#   the env table check: starts GOGO_GUI on fictional data, opens a row's menu on
#   the game page's overview (scrolled to, where the skin puts it lower) and edits
#   from it, then adds a variable from the table's header.
#   Each opens the app's prompt, closed with Esc. Then it reveals the secret row
#   and hides it, reveals it again and waits for it to mask itself after 30 s. A
#   screenshot of each (1-start, 2-menu, 3-edit, 4-closed, 5-add, 6-closed,
#   7-revealed, 8-hidden, 9-revealed, 10-expired), and 1b-revealed and 6b-revealed,
#   the screen once the row menu or the secret row is scrolled into view, kept only
#   when that reveal changed the screen. Takes run's options; CI runs it at
#   --size 1600x1000, where the table is in view.
#
# saves [options] -- GOGO_GUI
#   the cloud-save check: starts GOGO_GUI on fictional data, goes to the cloud
#   saves route, presses Back up cloud saves and closes its card, then presses
#   Pull, answers the conflict it asks about, confirms the card and holds its
#   strong confirmation. A screenshot of each (1-start, 2-saves, 3-backup,
#   4-closed, 5-conflict, 5-conflict-picked, 6-card, 7-hold, 8-queued, 9-noted-gone:
#   after the note of the queued job is gone). Takes run's options.
#
# account [options] -- GOGO_GUI
#   the account menu and DLC check: starts GOGO_GUI on fictional data, opens the
#   account menu from the shell's row with the pointer, chooses Sign out and closes
#   its card, then goes to the game's DLC tab, presses Add on a DLC and closes that
#   card. A screenshot of each (1-start, 2-menu, 3-card, 4-closed, 5-dlc,
#   6-dlc-card, 7-dlc-closed). Takes run's options.
#
# tour [--skin NAME] [--mode dark|light] [--size WxH] [--big-screen] [--no-states] -- GOGO_GUI
#   the review tour, screenshots for a visual review, not a check of CI's: on each
#   built-in skin (or NAME) in dark and light (or the one mode) it starts GOGO_GUI on
#   fictional data and opens every state a plain start doesn't show, with a screenshot
#   of each, <skin>-<mode>-NN-<state>.png: hover, pressed, focus, the More and account
#   menus, the palette empty and typed into, an inline plan card, a dropdown open, the
#   env table's row menu and Edit prompt, the game tabs DLC, Cloud saves, Linux setup
#   and Files, the Library as grid and list, the cloud-save dialogs of `saves` (a
#   modal plan card, a prompt, the hold confirmation and a hold let go half-way), and
#   Remove's typed confirmation with its disabled button, empty and partly typed.
#   Nothing is confirmed: every card and dialog is closed with Esc. Then, unless
#   --no-states, it starts each --fixture-state once (<skin>-<mode>-<state>.png). Each
#   is its own run with its own folder and time limit; a state that isn't reached is
#   in that run's missed.txt and the tour goes on. The end lists the runs, what each
#   missed and where the screenshots are; the exit code is 1 if anything failed.
#   --size WxH sets the output (1280x800), --big-screen starts the application in big
#   screen: both are for a tour of the small and the large layouts, where the game page's
#   tabs and the cloud-save buttons are past the first screen and a state scrolls to them
#   as a user would. The runs and screenshots then carry the size or "big" in their names.
#   The default matrix is the one at 1280x800.
#
# self-test
#   checks the sandbox, the screenshot and the teardown with a small Wayland
#   client, so it needs no build.
#
# ci [--shard N/3] -- GOGO_GUI
#   everything CI runs: the self-test and every check above on GOGO_GUI (built with
#   the fixture feature), input, saves, account, env, scale, compact and mode on each
#   built-in skin, or one of the three shards CI runs side by side. Run it in the
#   .#lavapipe shell. A failed check doesn't stop the rest; the end names those that
#   failed and the exit code is 1. A new check goes in ci_checks and ci_check below,
#   not in the workflow.
#
# Controls are found by name, not by where one skin draws them. A build with the
# fixture feature, run with --fixture, writes the presented frame's controls to
# $OUT/targets.tsv (GOGO_GUI_TARGETS): layer, role, accessible name, box in window
# logical px and state flags, from the tree a screen reader gets. Names match
# exactly unless --glob is given. click_on, point_at
# and wait_target read it through scripts/gui-targets.py; a name that never shows
# fails within 10 s and lists the names the frame did have. A normal build has none
# of this (nix/gui.nix checks).
#
# Output: target/gui-headless/<name>.<pid>/ with screenshots and logs; its path
# is the last line on stdout. Exit codes: 0 ok; 1 the application didn't show,
# ended early or ran out of time; 2 usage; 3 the harness itself failed.
#
# The sandbox has no network, no host sockets, no home folder and no host
# graphics driver. Besides /nix it sees only the output folder and, read-only,
# the repository's scripts/ and COMMAND itself (and, for reload, inspect and
# import, the built-in skin): nothing else of the repository.
# COMMAND must therefore be in the repository or /nix.
set -euo pipefail

REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)"
SELF="$REPO/scripts/gui-headless.sh"
HELPER="$REPO/scripts/linux-e2e-helper.py"
ROOT="$REPO/target/gui-headless"
RUNTIME_DIR=/run/gui
# The reload check's bounds. From writing a skin file to the application's own line that
# it reloaded, at most. CI runs printed 321-648 ms for it (40 samples, both legs of the
# check); the bound keeps a wide margin over that, as a flaky check costs more than a
# slow one.
RELOAD_EVENT_MS=3000
# From that line to the screen that shows the skin, at most. The aim is a second (#548);
# debug builds with software rendering on a shared runner need the room: CI printed
# 180-728 ms.
RELOAD_MS=3000
# A screen that differs from the empty compositor by this much shows a window.
SHOWN_PCT=2

log() { printf '[gui-headless] %s\n' "$*" >&2; }
die() { log "error: $1"; exit "${2:-3}"; }
usage() { sed -n '2,/^# COMMAND must therefore/p' "$SELF" | sed 's/^# \{0,1\}//' >&2; exit 2; }

# --- inside the sandbox -------------------------------------------------------

helper() { python3 -I "$HELPER" "$@"; }

# changed_pct of two PNGs, as a whole number.
changed() {
    helper diff "$1" "$2" | python3 -I -c 'import json,sys; print(int(json.load(sys.stdin)["changed_pct"]))'
}

start_sway() {
    local conf="$OUT/sway.conf" env_file="$OUT/sway.env"
    cat >"$conf" <<EOF
xwayland disable
output HEADLESS-1 resolution $SIZE scale 1
default_border none
default_floating_border none
focus_follows_mouse no
exec env -0 > "$env_file.tmp" && mv "$env_file.tmp" "$env_file"
EOF
    sway --config "$conf" >"$OUT/sway.log" 2>&1 &
    SWAY_PID=$!
    for _ in $(seq 300); do
        [ -e "$env_file" ] && break
        kill -0 "$SWAY_PID" 2>/dev/null || die "sway ended at start (see sway.log)"
        sleep 0.1
    done
    [ -e "$env_file" ] || die "sway didn't start in 30 s (see sway.log)"
    local item
    while IFS= read -r -d '' item; do
        case "$item" in
        WAYLAND_DISPLAY=*) export WAYLAND_DISPLAY="${item#*=}" ;;
        SWAYSOCK=*) export SWAYSOCK="${item#*=}" ;;
        esac
    done <"$env_file"
    rm -f "$env_file"
    for _ in $(seq 100); do
        [ -S "$RUNTIME_DIR/${WAYLAND_DISPLAY:-none}" ] && return 0
        sleep 0.1
    done
    die "no Wayland socket (see sway.log)"
}

# The only display in the sandbox is the headless sway: nothing here can reach
# the host's.
check_isolation() {
    local sockets=("$RUNTIME_DIR"/wayland-*) found=() s
    for s in "${sockets[@]}"; do [ -S "$s" ] && found+=("$s"); done
    [ "${#found[@]}" = 1 ] && [ "${found[0]}" = "$RUNTIME_DIR/$WAYLAND_DISPLAY" ] ||
        die "unexpected Wayland sockets: ${found[*]-none}"
    [ -z "${DISPLAY:-}" ] || die "DISPLAY is set inside the sandbox"
    [ ! -e /tmp/.X11-unix ] || die "an X socket is visible inside the sandbox"
    [ ! -e /run/user ] || die "the host's runtime folder is visible inside the sandbox"
}

shot() { grim "$OUT/$1.png" 2>>"$OUT/sway.log" || die "grim failed (see sway.log)"; }

# The application gets the dev shell's libraries; sway and grim must not.
start_app() {
    # A fixture build lists the presented controls there (scripts/gui-targets.py).
    local env=("GOGO_GUI_RENDERER=$RENDERER" "GUI_OUT=$OUT" "GOGO_GUI_TARGETS=$OUT/targets.tsv")
    # The skin for every start of the run, restarts included.
    local chosen=()
    [ -z "$SKIN" ] || chosen=(--skin "$SKIN")
    [ -z "${APP_LD_LIBRARY_PATH:-}" ] || env+=("LD_LIBRARY_PATH=$APP_LD_LIBRARY_PATH")
    [ -z "${APP_VK_DRIVER_FILES:-}" ] || env+=("VK_DRIVER_FILES=$APP_VK_DRIVER_FILES")
    [ -z "${APP_WGPU_BACKEND:-}" ] || env+=("WGPU_BACKEND=$APP_WGPU_BACKEND")
    [ -z "${APP_RUST_LOG:-}" ] || env+=("RUST_LOG=$APP_RUST_LOG")
    rm -f "$OUT/targets.tsv" # a run before this one's
    env "${env[@]}" "$@" "${chosen[@]}" >"$OUT/app.log" 2>&1 &
    APP_PID=$!
}

app_alive() { kill -0 "$APP_PID" 2>/dev/null; }

# Waits until the application printed TEXT at least N times.
wait_log() { # text [n]
    local want="${2:-1}"
    step "wait_log: $1"
    until [ "$(grep -cF -- "$1" "$OUT/app.log" || true)" -ge "$want" ]; do
        app_alive || { log "the application ended (see app.log)"; return 1; }
        sleep 0.1
    done
}

# Notes the step the scenario is on, for the message of a run that ends over its limit.
step() { # what
    printf '%s\n' "$1" >"$OUT/.step"
}

# Waits until the screen is no longer empty, then until it holds still.
wait_shown() { # name
    step "wait_shown: $1"
    until shot "$1" && [ "$(changed "$OUT/blank.png" "$OUT/$1.png")" -ge "$SHOWN_PCT" ]; do
        app_alive || { log "the application ended (see app.log)"; return 1; }
        sleep 0.1
    done
    settle "$1"
}

settle() { # name
    for _ in $(seq 50); do
        sleep 0.3
        mv "$OUT/$1.png" "$OUT/.previous.png"
        shot "$1"
        [ "$(changed "$OUT/.previous.png" "$OUT/$1.png")" = 0 ] && break
    done
    rm -f "$OUT/.previous.png"
}

stop_app() {
    kill -TERM "$APP_PID" 2>/dev/null || true
    wait "$APP_PID" 2>/dev/null || true
}

scenario_run() {
    start_app "$@"
    [ -z "$READY" ] || wait_log "$READY" || return 1
    wait_shown frame || return 1
    stop_app
}

# Whether the top halves of two screenshots are the same pixels.
same_top() { # a b
    python3 -I -c '
import importlib.util, sys
spec = importlib.util.spec_from_file_location("helper", sys.argv[1])
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)
a, b = (helper.read_png(p) for p in sys.argv[2:4])
half = a[1] // 2
sys.exit(a[:3] != b[:3] or a[3][:half] != b[3][:half])
' "$HELPER" "$OUT/$1.png" "$OUT/$2.png"
}

# Waits until the screen differs from the screenshot BEFORE, then shoots it. Gives up
# after SECS (20).
shot_changed() { # name before [secs]
    local until=$((SECONDS + ${3:-20}))
    step "shot_changed: $1"
    until shot "$1" && [ "$(helper diff "$OUT/$2.png" "$OUT/$1.png")" != '{"changed_pct": 0.0}' ]; do
        app_alive || { log "the application ended (see app.log)"; return 1; }
        [ "$SECONDS" -lt "$until" ] || { log "$1: the screen did not change from $2 in ${3:-20} s"; return 1; }
        sleep 0.1
    done
    settle "$1"
}

# How many times the application has printed TEXT so far.
logged() { grep -cF -- "$1" "$OUT/app.log" || true; }

check() { # what command…
    local what="$1"
    step "check: $what"
    shift
    "$@" || { log "reload check failed: $what"; return 1; }
}

# The pixels on screen, as one line to compare.
screen_sum() {
    grim -t ppm "$OUT/.now.ppm" 2>>"$OUT/sway.log" || die "grim failed (see sway.log)"
    sha256sum <"$OUT/.now.ppm"
}

# Runs COMMAND, which writes a skin file, and times its two legs: until the application
# says EVENT (a line of app.log, new since now), and from then until the screen shows
# something else: nothing else changes it here. Each leg has its own bound; a line that
# never comes is a failure that says so.
shown_within() { # what event command…
    local what="$1" event="$2" before now start t=0 at_event="" seen
    shift 2
    seen="$(logged "$event")"
    before="$(screen_sum)"
    start="$(date +%s%N)"
    "$@" || return 1
    while true; do
        # The line is looked for before and after each screenshot, which takes a while: leg
        # 1 can be over-reported and leg 2 under-reported by about one screenshot period,
        # so the printed leg 2 is a lower bound.
        [ -n "$at_event" ] || [ "$(logged "$event")" -le "$seen" ] ||
            at_event=$((($(date +%s%N) - start) / 1000000))
        now="$(screen_sum)"
        t=$((($(date +%s%N) - start) / 1000000))
        [ -n "$at_event" ] || [ "$(logged "$event")" -le "$seen" ] || at_event="$t"
        [ "$now" = "$before" ] || break
        app_alive || { log "the application ended (see app.log)"; return 1; }
        if [ -z "$at_event" ] && [ "$t" -gt "$RELOAD_EVENT_MS" ]; then
            log "reload check failed: $what: no \"$event\" line in app.log after $t ms"
            return 1
        fi
        if [ -n "$at_event" ] && [ "$((t - at_event))" -gt $((RELOAD_MS + 2000)) ]; then
            log "reload check failed: $what: nothing new on screen $((t - at_event)) ms after \"$event\""
            return 1
        fi
        sleep 0.02
    done
    rm -f "$OUT/.now.ppm"
    if [ -z "$at_event" ]; then
        log "reload check failed: $what: the screen changed, but app.log has no new \"$event\" line"
        return 1
    fi
    log "$what: write -> \"$event\" $at_event ms, then on screen after $((t - at_event)) ms"
    [ "$at_event" -le "$RELOAD_EVENT_MS" ] ||
        { log "reload check failed: $what: \"$event\" came after $at_event ms, over $RELOAD_EVENT_MS ms"; return 1; }
    [ "$((t - at_event))" -le "$RELOAD_MS" ] ||
        { log "reload check failed: $what: on screen $((t - at_event)) ms after \"$event\", over $RELOAD_MS ms"; return 1; }
}

break_route() { printf '\nnonsense {\n' >>"$1"; }

scenario_reload() {
    local skin="$OUT/skin/default" route
    mkdir -p "$OUT/skin"
    cp -r --no-preserve=mode "$REPO/crates/gogo-skins/skins/default" "$skin"
    route="$skin/routes/game.kdl"
    cp "$route" "$OUT/game.kdl.good"

    start_app "$@" --fixture --dev "$skin"
    wait_log "gui: skin loaded" || return 1
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1

    # A colour edit shows.
    shown_within "an edit" "gui: skin reloaded" sed -i 's/accent "#7aa2ff"/accent "#ff7a45"/' "$skin/tokens.kdl" ||
        return 1
    wait_log "gui: skin reloaded" || return 1
    shot_changed 2-edited 1-start || return 1

    # A broken edit keeps the last good skin, with the error over it.
    shown_within "an error" "gui: skin reload failed" break_route "$route" || return 1
    wait_log "gui: skin reload failed" || return 1
    shot_changed 3-broken 2-edited || return 1
    check "the broken edit changed the skin on screen" same_top 2-edited 3-broken || return 1
    check "the error does not name the file" grep -qF "routes/game.kdl" "$OUT/app.log" || return 1

    # Mended, the panel goes.
    cp "$OUT/game.kdl.good" "$route"
    wait_log "gui: skin reloaded" 2 || return 1
    shot_changed 4-mended 3-broken || return 1
    check "mending did not bring the edited skin back" \
        test "$(changed "$OUT/2-edited.png" "$OUT/4-mended.png")" = 0 || return 1
    stop_app
    grep -F "gui: skin" "$OUT/app.log" >&2
}

# A pointer for the seat: a headless sway has no input devices, and sway's own
# `cursor` commands reach nobody without one. Lasts until the sandbox ends. sway has
# no wheel command, so the holder also sends the notches written to its pipe.
start_pointer() {
    mkfifo "$RUNTIME_DIR/wheel"
    python3 -I -c '
import importlib.util, sys, time
spec = importlib.util.spec_from_file_location("helper", sys.argv[1])
helper = importlib.util.module_from_spec(spec)
spec.loader.exec_module(helper)
device = helper.virtual_pointer(sys.argv[2])
print("ready", flush=True)
while True:
    with open(sys.argv[3]) as wheel:
        for line in wheel:
            msec = int(time.monotonic() * 1000)
            device.sendall(helper.pointer_scroll(int(line), msec))
' "$HELPER" "$RUNTIME_DIR/$WAYLAND_DISPLAY" "$RUNTIME_DIR/wheel" >"$OUT/pointer.log" 2>&1 &
    for _ in $(seq 100); do
        grep -q ready "$OUT/pointer.log" && return 0
        sleep 0.1
    done
    log "no virtual pointer (see pointer.log)"
    return 1
}

click() { # x y
    swaymsg -q seat - cursor set "$1" "$2"
    sleep 0.2
    swaymsg -q seat - cursor press button1
    sleep 0.1
    swaymsg -q seat - cursor release button1
}

# The centre of a control of the presented frame, as `x y`: ROLE and NAME exactly as
# the accessibility tree has them, options as scripts/gui-targets.py's `find` (--glob
# for shell patterns, --layer KIND, --nth N, --flag F, --timeout S). Waits up to 10 s.
target() { # [options] role name
    python3 -I "$REPO/scripts/gui-targets.py" find "$OUT/targets.tsv" "$@"
}

# Clicks a control by name: `click_on Tab Builds`, `click_on --nth 2 Button Pull`.
click_on() { # [options] role name
    local at
    step "click_on: $*"
    at="$(target "$@")" || { log "no target: $*"; return 1; }
    # shellcheck disable=SC2086 # `x y`
    click $at
}

# Moves the pointer onto a control by name.
point_at() { # [options] role name
    local at
    step "point_at: $*"
    at="$(target "$@")" || { log "no target: $*"; return 1; }
    # shellcheck disable=SC2086 # `x y`
    swaymsg -q seat - cursor set $at
}

# Waits until a control by name is on the presented frame.
wait_target() { # [options] role name
    step "wait_target: $*"
    target "$@" >/dev/null || { log "no target: $*"; return 1; }
}

# Scrolls the page down until a control by name is in view: a skin
# may lay it out further down than the window shows, and a small window or big screen
# puts more of the page past its end. When that way does not find it, the other way is
# tried too, back over the whole page. Bounded to a few screens each way, so that a
# control that is not there costs about half a minute, not more; leaves the pointer over
# the page.
reveal() { # [options] role name
    local main notches=6 i
    step "reveal: $*"
    target --timeout 1 "$@" >/dev/null 2>&1 && return 0
    main="$(target Region Main)" || { log "no target: Region Main"; return 1; }
    # shellcheck disable=SC2086 # `x y`
    swaymsg -q seat - cursor set $main
    for i in $(seq 24); do
        # 8 steps the first way, then 16 back the other way.
        if [ "$i" -le 8 ]; then scroll "$notches"; else scroll "$((-notches))"; fi
        target --timeout 1 "$@" >/dev/null 2>&1 && return 0
    done
    target --timeout 1 "$@" >/dev/null || { log "no target: $*"; return 1; }
}

# Scrolls the page to its very top, with the wheel: the start every tour state expects,
# whatever a state before scrolled to.
page_top() {
    local main
    step "page_top"
    main="$(target Region Main)" || { log "no target: Region Main"; return 1; }
    # shellcheck disable=SC2086 # `x y`
    swaymsg -q seat - cursor set $main
    scroll -200
    sleep 0.3
}

# `reveal`, then the settled screen as the baseline for the next `shot_changed`: a
# reveal that scrolled would otherwise let that pass on the scroll alone. When the screen
# differs from BEFORE it is kept as NAME and BASE names it; otherwise BASE is BEFORE.
reveal_shot() { # name before [options] role name
    local name="$1" before="$2"
    shift 2
    BASE="$before"
    reveal "$@" || return 1
    shot "$name"
    settle "$name"
    if [ "$(helper diff "$OUT/$before.png" "$OUT/$name.png")" != '{"changed_pct": 0.0}' ]; then
        BASE="$name"
    else
        rm -f "$OUT/$name.png"
    fi
}

# Wheel notches where the pointer is, positive down.
scroll() { # notches
    # Without a reader the write would block.
    timeout 5 tee "$RUNTIME_DIR/wheel" <<<"$1" >/dev/null
}

# The same for keys: `wtype` takes its keyboard away when it ends, so one that only
# sleeps keeps the seat's keyboard (and the window's focus on it) in place.
start_keyboard() {
    wtype -s 3600000 >"$OUT/keyboard.log" 2>&1 &
}

key() { wtype -s 200 -k "$1" -s 200; }
ctrl_k() { wtype -s 200 -M ctrl -k k -m ctrl -s 200; }

# The command palette, the one way the scenarios use it. Every step waits for the frame
# that shows the one before, so nothing is typed or pressed early on a slow machine; each
# wait is bounded and a failure names the step and what the palette did list.

# Opens it with Ctrl K and waits until its search field is drawn, focused.
palette_open() {
    local before i
    step "palette_open"
    before="$(grep -cF -- "gui: palette opened" "$OUT/app.log" || true)"
    ctrl_k
    for i in $(seq 100); do
        [ "$(grep -cF -- "gui: palette opened" "$OUT/app.log" || true)" -gt "$before" ] && break
        app_alive || { log "the application ended (see app.log)"; return 1; }
        [ "$i" = 100 ] && { log "palette check failed: Ctrl K did not open it"; return 1; }
        sleep 0.1
    done
    target --layer popup --flag focused TextInput Search >/dev/null ||
        { log "palette check failed: its search field was never drawn"; return 1; }
}

# Types TEXT into the open palette and waits until ROW is the highlighted command.
palette_type() { # text row
    step "palette_type: $1 -> $2"
    wtype -s 200 "$1" -s 200
    target --layer popup --flag selected ListBoxOption "$2" >/dev/null ||
        { log "palette check failed: typing '$1' did not highlight '$2'"; return 1; }
}

# Runs the command ROW found by typing TEXT: `palette settings "Go to Settings"`.
palette() { # text row
    palette_open || return 1
    palette_type "$1" "$2" || return 1
    step "palette: Return on $2"
    key Return
}

scenario_input() {
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1

    click_on Tab DLC || return 1 # one no skin opens the page on
    shot_changed 2-tab 1-start || return 1

    click_on Button Library || return 1
    wait_log "gui: route library" || return 1
    shot_changed 3-route 2-tab || return 1

    point_at Region Main || return 1 # over the library, longer than the window
    sleep 0.2
    scroll 3
    shot_changed 3-scrolled 3-route || return 1
    scroll -3
    shot_changed 3-top 3-scrolled || return 1

    key Escape
    wait_log "gui: route game" || return 1
    shot_changed 4-back 3-route || return 1

    key Tab
    shot_changed 5-focus 4-back || return 1

    click_on Tab Snapshots || return 1
    shot_changed 6-snapshots 5-focus || return 1

    # A dialog: it asks for a name, starting on Cancel.
    click_on --glob Button "Create snapshot*" || return 1
    wait_log "gui: dialog prompt" || return 1
    shot_changed 7-prompt 6-snapshots || return 1

    sleep 0.7                          # a press counts once the dialog has been up
    wtype -M shift -k Tab -m shift     # to the field
    wtype -s 200 "Before Act 2" -s 200 # typed text, with its case
    shot_changed 8-typed 7-prompt || return 1

    wtype -M ctrl -k a -m ctrl -s 200 # all of it selected
    shot_changed 8a-selected 8-typed || return 1
    # Copied, then pasted once at the end: the clipboard goes there and back. Each step is
    # only seen as a change on screen; the field's text is not readable.
    wtype -M ctrl -k c -m ctrl -s 200 -k End -s 200
    shot_changed 8b-end 8a-selected || return 1
    wtype -M ctrl -k v -m ctrl -s 200
    shot_changed 8c-pasted 8b-end || return 1
    wtype -M ctrl -k z -m ctrl # and taken back
    shot_changed 8d-undone 8c-pasted || return 1

    key Tab
    key Tab # past Cancel to the answer
    key Return
    wait_log "gui: dialog plan card" || return 1
    shot_changed 9-card 8-typed || return 1

    sleep 0.7
    key Return # nothing is focused: the card's confirm
    shot_changed 10-done 9-card || return 1

    # The command palette: Ctrl K, a search, Enter on what it highlights, Esc.
    palette_open || return 1
    shot_changed 11-palette 10-done || return 1
    palette_type queue "Go to Queue" || return 1
    shot_changed 12-search 11-palette || return 1
    key Down
    key Up
    target --layer popup --flag selected ListBoxOption "Go to Queue" >/dev/null || return 1
    key Return
    wait_log "gui: route queue" || return 1
    shot_changed 13-chosen 12-search || return 1
    palette_open || return 1
    shot_changed 14-again 13-chosen || return 1
    key Escape
    shot_changed 15-closed 14-again || return 1
    stop_app
    grep -F "gui: route" "$OUT/app.log" >&2
    input_more "$@"
}

# The compact top bar's More menu by keyboard, in a 640x400 window: Tab reaches it
# after Updates, Enter opens it, Down and Up move in it, and Esc closes it with focus
# back on the menu's button.
input_more() { # command…
    local more="More pages, Doctor warnings in 1 game"
    resize_output 640x400 1
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 16-compact || return 1
    for _ in $(seq 10); do
        key Tab
        ! target --timeout 1 --flag focused Button Updates >/dev/null 2>&1 || break
    done
    wait_target --flag focused Button Updates || return 1
    key Tab
    wait_target --flag focused Button "$more" || return 1
    key Return
    wait_target --layer popup --flag focused MenuItem "Cloud saves" || return 1
    key Down
    wait_target --layer popup --flag focused MenuItem "Installed apps" || return 1
    key Up
    wait_target --layer popup --flag focused MenuItem "Cloud saves" || return 1
    shot_changed 17-more 16-compact || return 1
    key Escape
    wait_target --flag focused Button "$more" || return 1
    shot_changed 18-closed 17-more || return 1
    stop_app
}

# From anywhere: the cloud saves route, Back up's card closed with Esc, then Pull's
# conflict question, answered, its card, and the hold confirmation the card leads to,
# left up. Each screenshot is named by the caller; BEFORE is the screen before it.
saves_to_hold() { # before saves backup closed conflict card hold
    local routes cards prompts
    routes="$(logged "gui: route saves")" cards="$(logged "gui: dialog plan card")"
    prompts="$(logged "gui: dialog prompt")"
    palette "cloud saves" "Go to Cloud saves" || return 1
    wait_log "gui: route saves" $((routes + 1)) || return 1
    shot_changed "$2" "$1" || return 1

    reveal Button "Back up cloud saves of Example Quest" || return 1
    click_on Button "Back up cloud saves of Example Quest" || return 1
    wait_log "gui: dialog plan card" $((cards + 1)) || return 1
    shot_changed "$3" "$2" || return 1
    key Escape
    shot_changed "$4" "$3" || return 1

    sleep 0.3
    reveal Button "Pull saves of Example Quest" || return 1
    click_on Button "Pull saves of Example Quest" || return 1
    wait_log "gui: dialog prompt" $((prompts + 1)) || return 1
    shot_changed "$5" "$4" || return 1

    sleep 0.7 # a press counts once the dialog has been up
    click_on --layer dialog Button "Keep the cloud's saves/campaign.sav" || return 1
    shot_changed "$5-picked" "$5" || return 1
    click_on --layer dialog Button Apply || return 1
    wait_log "gui: dialog plan card" $((cards + 2)) || return 1
    shot_changed "$6" "$5" || return 1

    local strong
    strong="$(logged "gui: dialog destructive confirmation")"
    sleep 0.7
    key Return # nothing is focused: the card's confirm
    wait_log "gui: dialog destructive confirmation" $((strong + 1)) || return 1
    shot_changed "$7" "$6"
}

# On the fictional data: a cloud-save backup's card, then a pull with its conflict
# question, card and hold.
scenario_saves() {
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1
    saves_to_hold 1-start 2-saves 3-backup 4-closed 5-conflict 6-card 7-hold || return 1

    sleep 0.7
    point_at --glob --layer alert Button "Hold to Pull*" || return 1
    sleep 0.2
    swaymsg -q seat - cursor press button1
    sleep 1.5 # longer than the hold
    swaymsg -q seat - cursor release button1
    shot_changed 8-queued 7-hold || return 1
    # The note of the queued job goes on the app's own timer, with nothing pressed.
    shot_changed 9-noted-gone 8-queued || return 1
    stop_app
    grep -F "gui: dialog" "$OUT/app.log" >&2
}

# On the fictional data: the account menu's sign-out card, then a DLC card.
scenario_account() {
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1

    click_on Button "Account: player-one" || return 1
    wait_log "gui: account menu opened" || return 1
    shot_changed 2-menu 1-start || return 1
    sleep 0.3
    click_on --glob --layer popup "*" "Sign out*" || return 1
    wait_log "gui: dialog plan card" || return 1
    shot_changed 3-card 2-menu || return 1
    key Escape
    shot_changed 4-closed 3-card || return 1

    sleep 0.3
    click_on Tab DLC || return 1
    shot_changed 5-dlc 4-closed || return 1
    sleep 0.3
    click_on Button "Add Extra Episode" || return 1 # the DLC that isn't installed
    wait_log "gui: dialog plan card" 2 || return 1
    shot_changed 6-dlc-card 5-dlc || return 1
    key Escape
    shot_changed 7-dlc-closed 6-dlc-card || return 1
    stop_app
    grep -E "gui: (account|dialog)" "$OUT/app.log" >&2
}

# From the game page: the env table's first row menu, and the Edit prompt it opens,
# closed with Esc. Screenshots named by the caller; BEFORE is the screen before them, and
# REVEALED the screen once the row is in view, kept only when that differs from BEFORE
# (by default a hidden one the tour's clean-up removes).
env_row_edit() { # before menu prompt closed [revealed]
    # The table is on the overview, which a skin may lay out past the window's end. In a
    # narrow window the tabs themselves can be below the cover column.
    reveal Tab Overview || return 1
    click_on Tab Overview || return 1
    reveal_shot "${5:-.after-revealed-$2}" "$1" Button "Actions for DXVK_HUD" || return 1
    click_on Button "Actions for DXVK_HUD" || return 1 # the first row's menu
    shot_changed "$2" "$BASE" || return 1
    local prompts
    prompts="$(logged "gui: dialog prompt")"
    key Return # its first entry: Edit
    wait_log "gui: dialog prompt" $((prompts + 1)) || return 1
    shot_changed "$3" "$2" || return 1
    key Escape
    shot_changed "$4" "$3"
}

scenario_env() {
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1
    env_row_edit 1-start 2-menu 3-edit 4-closed 1b-revealed || return 1

    click_on Button "Add a variable" || return 1
    wait_log "gui: dialog prompt" 2 || return 1
    shot_changed 5-add 4-closed || return 1
    key Escape
    shot_changed 6-closed 5-add || return 1

    # The secret row, maybe further down.
    reveal_shot 6b-revealed 6-closed Button "Reveal EXAMPLE_API_TOKEN" || return 1
    click_on Button "Reveal EXAMPLE_API_TOKEN" || return 1
    shot_changed 7-revealed "$BASE" || return 1
    click_on Button "Hide EXAMPLE_API_TOKEN" || return 1
    shot_changed 8-hidden 7-revealed || return 1

    click_on Button "Reveal EXAMPLE_API_TOKEN" || return 1
    shot_changed 9-revealed 8-hidden || return 1
    local shown=$SECONDS
    # Nothing is touched: the shell's own wake-up masks it.
    shot_changed 10-expired 9-revealed 45 || return 1
    check "the value was masked before its time" test $((SECONDS - shown)) -ge 27 ||
        return 1
    stop_app
}

presented() { grep -cF -- "gui: frame presented" "$OUT/app.log" || true; }

# Waits for more than COUNT frames, then until none has followed for 3 s: a slow
# machine can take over a second to draw one.
quiet_after() { # count
    local last=-1 now still=0
    until [ "$(presented)" -gt "$1" ]; do
        app_alive || { log "the application ended (see app.log)"; return 1; }
        sleep 0.1
    done
    for _ in $(seq 30); do
        now="$(presented)"
        if [ "$now" = "$last" ]; then still=$((still + 1)); else still=0; fi
        [ "$still" -ge 3 ] && return 0
        last="$now"
        sleep 1
    done
    log "idle check failed: frames never stop"
    return 1
}

no_frames_since() { # count what
    local now
    sleep 0.5
    now="$(presented)"
    [ "$now" = "$1" ] || { log "idle check failed: $((now - $1)) frames $2"; return 1; }
}

scenario_idle() {
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1
    local builds library nothing="700 700" # over nothing
    builds="$(target Tab Builds)" || return 1
    library="$(target Button Library)" || return 1
    # shellcheck disable=SC2086 # `x y`
    swaymsg -q seat - cursor set $nothing
    quiet_after 0 || return 1

    local frames
    frames="$(presented)"
    sleep 5
    no_frames_since "$frames" "while left alone" || return 1

    for _ in 1 2 3 4 5; do
        # shellcheck disable=SC2086 # `x y`
        swaymsg -q seat - cursor set $builds
        sleep 0.1
        # shellcheck disable=SC2086
        swaymsg -q seat - cursor set $library
        sleep 0.1
        # shellcheck disable=SC2086
        swaymsg -q seat - cursor set $nothing
        sleep 0.1
    done
    no_frames_since "$frames" "as the pointer moved" || return 1

    click_on Button Library || return 1 # the count has to move, or it proves nothing
    wait_log "gui: route library" || return 1
    quiet_after "$frames" || return 1

    frames="$(presented)"
    palette_open || return 1
    quiet_after "$frames" || return 1
    frames="$(presented)"
    sleep 3
    no_frames_since "$frames" "with the palette open" || return 1
    shot 2-end # a picture for review, not a check
    stop_app
}

scenario_inspect() {
    local skin="$OUT/skin/default" routes
    mkdir -p "$OUT/skin"
    cp -r --no-preserve=mode "$REPO/crates/gogo-skins/skins/default" "$skin"

    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture --dev "$skin"
    wait_log "gui: skin loaded" || return 1
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1
    swaymsg -q seat - cursor set 700 760 # over nothing

    key F12
    wait_log "gui: inspector opened" || return 1
    shot_changed 2-open 1-start || return 1

    routes="$(grep -cF -- "gui: route" "$OUT/app.log" || true)"
    # The game's title, found while the page is still read: picking covers it.
    local title x y
    title="$(target Label "Example Quest")" || return 1
    read -r x y <<<"$title"
    click_on Button "Pick a node" || return 1
    wait_log "gui: inspector picking" || return 1
    shot_changed 3-picking 2-open || return 1
    swaymsg -q seat - cursor set "$x" "$y" # onto the game's title
    shot_changed 4-hover 3-picking || return 1

    local frames
    frames="$(presented)"
    for _ in 1 2 3 4 5; do
        swaymsg -q seat - cursor set $((x + 2)) "$y"
        sleep 0.1
        swaymsg -q seat - cursor set "$x" "$y"
        sleep 0.1
    done
    no_frames_since "$frames" "as the pointer stayed on one node" || return 1

    click "$x" "$y"
    wait_log "gui: inspector selected" || return 1
    shot_changed 5-selected 4-hover || return 1
    check "the pick does not name a file of the skin" \
        grep -qE "gui: inspector selected root/[^ ]+ routes/game.kdl:[0-9]+:[0-9]+" "$OUT/app.log" || return 1
    check "picking went somewhere" \
        test "$(grep -cF -- "gui: route" "$OUT/app.log" || true)" = "$routes" || return 1

    swaymsg -q seat - cursor set 700 760
    frames="$(presented)"
    sleep 3
    no_frames_since "$frames" "with the inspector open" || return 1

    key F12
    wait_log "gui: inspector closed" || return 1
    shot_changed 6-closed 5-selected || return 1
    check "closing did not give the page back as it was" \
        test "$(changed "$OUT/1-start.png" "$OUT/6-closed.png")" = 0 || return 1

    key F12
    wait_log "gui: inspector opened" 2 || return 1
    shot_changed 7-open 6-closed || return 1
    sed -i 's/accent "#7aa2ff"/accent "#ff7a45"/' "$skin/tokens.kdl"
    wait_log "gui: skin reloaded" || return 1
    shot_changed 8-edited 7-open || return 1
    stop_app
    grep -F "gui: inspector" "$OUT/app.log" >&2
}

# Whether two screenshots differ at all.
differ() { # a b
    [ "$(helper diff "$OUT/$1.png" "$OUT/$2.png")" != '{"changed_pct": 0.0}' ]
}

# Writes $OUT/good.zip, the built-in skin as `headless` with another accent, and
# $OUT/bad.zip, the same with a file that would land outside the skin folder.
make_skin_zips() {
    python3 -I -c '
import pathlib, sys, zipfile
skin, out = pathlib.Path(sys.argv[1]), pathlib.Path(sys.argv[2])
files = {p.relative_to(skin).as_posix(): p.read_bytes() for p in skin.rglob("*") if p.is_file()}
def edit(name, old, new):
    assert old in files[name], (name, old)
    files[name] = files[name].replace(old, new)
edit("skin.kdl", b"skin \"default\"", b"skin \"headless\"")
edit("tokens.kdl", b"accent \"#7aa2ff\"", b"accent \"#ff7a45\"")
edit("tokens.kdl", b"bg0 \"#121314\"", b"bg0 \"#1c1210\"")
for name, extra in (("good.zip", {}), ("bad.zip", {"../escaped.txt": b"x"})):
    with zipfile.ZipFile(out / name, "w", zipfile.ZIP_DEFLATED) as z:
        for path, data in sorted({**files, **extra}.items()):
            z.writestr(path, data)
' "$REPO/crates/gogo-skins/skins/default" "$OUT"
}

# "Import skin…" from the palette, with PATH typed into its dialog and Continue pressed.
# `n` counts the dialogs that have asked something so far, this one included.
import_path() { # path n
    palette "import skin" "Import skin…" || return 1
    wait_log "gui: dialog prompt" "$2" || return 1
    sleep 0.7                          # a press counts once the dialog has been up
    wtype -M shift -k Tab -m shift     # to the field
    wtype -s 200 "$1" -s 200
    key Tab
    key Tab # past Cancel to the answer
    key Return
}

scenario_import() {
    export GOGO_HOME="$OUT/home/gogo"
    make_skin_zips || return 1
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1

    import_path "$OUT/bad.zip" 1 || return 1
    wait_log "gui: skin import refused" || return 1
    wait_log "gui: dialog error" || return 1
    shot_changed 3-refused 1-start || return 1
    check "the refused import installed something" test ! -e "$GOGO_HOME/skins" || return 1
    check "the refused import wrote outside" test ! -e "$GOGO_HOME/escaped.txt" || return 1
    sleep 0.7
    key Escape

    import_path "$OUT/good.zip" 2 || return 1
    wait_log "gui: dialog prompt" 3 || return 1 # what is in it
    shot_changed 4-card 3-refused || return 1
    check "installed before it was confirmed" test ! -e "$GOGO_HOME/skins/headless" || return 1
    sleep 0.7
    key Tab # past Cancel to Install
    key Return
    wait_log "gui: skin imported headless" || return 1
    wait_log "gui: dialog prompt" 4 || return 1 # use it now?
    shot_changed 5-installed 4-card || return 1
    check "the skin is not in the skin folder" test -f "$GOGO_HOME/skins/headless/skin.kdl" || return 1
    sleep 0.7
    key Tab
    key Tab # past Cancel and No to Yes
    key Return
    wait_log "gui: skin chosen headless" || return 1
    shot_changed 6-used 1-start || return 1
    stop_app

    start_app "$@" --fixture
    wait_log "gui: skin chosen headless" || return 1
    wait_log "gui: frame presented" || return 1
    wait_shown 7-restarted || return 1
    check "the choice was not kept" differ 1-start 7-restarted || return 1

    palette "default skin" "Use the default skin" || return 1
    wait_log "gui: skin chosen default" || return 1
    shot_changed 8-default 7-restarted || return 1

    stop_app
    grep -F "gui: skin" "$OUT/app.log" >&2
}

# The built-in skins, by their buttons on the Default skin's settings page. Apart from
# `import`: the two would not fit in one run's time limit together on a slow runner.
scenario_builtins() {
    export GOGO_HOME="$OUT/home/gogo"
    start_pointer || return 1
    start_keyboard
    choose_built_in slab "$@" || return 1
    choose_built_in instrument "$@" || return 1
}

# Chooses the built-in skin NAME with its button on the Default skin's settings page,
# sees that a restart keeps it, and goes back to the Default skin through the palette.
choose_built_in() { # name command…
    local name="$1"
    shift
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    palette settings "Go to Settings" || return 1
    wait_log "gui: route settings" || return 1
    wait_shown "$name-1-settings" || return 1
    click_on Button "Use the $name skin" || return 1
    # Bounded, so that a click that did nothing says so instead of running out the clock.
    for _ in $(seq 100); do
        grep -qF -- "gui: skin chosen $name" "$OUT/app.log" && break
        sleep 0.1
    done
    check "clicking Use the $name skin did not choose it (see $name-1-settings.png)" \
        grep -qF -- "gui: skin chosen $name" "$OUT/app.log" || return 1
    shot_changed "$name-2-chosen" "$name-1-settings" || return 1
    stop_app

    start_app "$@" --fixture
    wait_log "gui: skin chosen $name" || return 1
    wait_log "gui: frame presented" || return 1
    wait_shown "$name-3-restarted" || return 1

    palette_open || return 1
    shot_changed "$name-5-palette" "$name-3-restarted" || return 1
    palette_type "default skin" "Use the default skin" || return 1
    shot_changed "$name-6-typed" "$name-5-palette" || return 1
    key Return
    # Bounded, so that a palette which did not choose says so, with what it showed.
    for _ in $(seq 100); do
        grep -qF -- "gui: skin chosen default" "$OUT/app.log" && break
        sleep 0.1
    done
    if ! grep -qF -- "gui: skin chosen default" "$OUT/app.log"; then
        shot "$name-7-stuck"
        check "the palette did not choose the Default skin on $name (see $name-6-typed.png and $name-7-stuck.png)" false
        return 1
    fi
    shot_changed "$name-4-default" "$name-3-restarted" || return 1
    stop_app
    grep -F "gui: skin" "$OUT/app.log" >&2
}

# "Appearance: WHAT" from the palette, as the palette names it.
appearance() { # what
    palette "appearance: $1" "Appearance: $1"
}

scenario_mode() {
    export GOGO_HOME="$OUT/home/gogo"
    # The skin draws SKIN_MODE unless told otherwise: the run chooses the other.
    local first="${SKIN_MODE:-dark}" other=light
    [ "$first" = dark ] || other=dark
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 1-start || return 1

    appearance "$other" || return 1
    wait_log "gui: setting gui.mode $other" || return 1
    shot_changed "2-$other" 1-start || return 1
    stop_app

    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 3-restarted || return 1
    check "the choice was not kept" differ 1-start 3-restarted || return 1
    stop_app

    start_app "$@" --fixture --mode "$first"
    wait_log "gui: frame presented" || return 1
    wait_shown 4-once || return 1
    check "--mode $first did not draw the $first page" \
        test "$(changed "$OUT/1-start.png" "$OUT/4-once.png")" = 0 || return 1

    # Nothing prefers a mode here, so following the desktop is the skin's own.
    appearance "follow the desktop" || return 1
    wait_log "gui: setting gui.mode system" || return 1
    stop_app
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    wait_shown 5-system || return 1
    check "following the desktop was not kept" \
        test "$(changed "$OUT/1-start.png" "$OUT/5-system.png")" = 0 || return 1
    stop_app
}

# An output of SIZE and SCALE from now on, for the next application to open on.
resize_output() { # size scale
    swaymsg -q output HEADLESS-1 resolution "$1" scale "$2"
    sleep 0.5
}

# Starts a fictional window and waits until it is on screen as NAME.
scale_start() { # name command…
    local name="$1"
    shift
    start_app "$@" || return 1
    wait_log "gui: frame presented" || return 1
    wait_shown "$name"
}

scenario_scale() {
    export GOGO_HOME="$OUT/home/gogo"
    start_pointer || return 1
    start_keyboard

    scale_start 1-start "$@" --fixture || return 1
    stop_app

    scale_start 2-big "$@" --fixture --big-screen || return 1
    check "--big-screen drew the same window" differ 1-start 2-big || return 1
    click_on Button Library || return 1
    wait_log "gui: route library" || return 1
    shot_changed 3-library 2-big || return 1

    palette settings "Go to Settings" || return 1
    wait_log "gui: route settings" || return 1
    shot_changed 4-settings 3-library || return 1
    reveal Switch "Big screen" || return 1
    click_on Switch "Big screen" || return 1
    # Bounded, so that a click that did nothing says so instead of running out the clock.
    for _ in $(seq 100); do
        grep -qF -- "gui: setting gui.big_screen false" "$OUT/app.log" && break
        sleep 0.1
    done
    check "clicking Big screen did not turn it off (see 4-settings.png)" \
        grep -qF -- "gui: setting gui.big_screen false" "$OUT/app.log" || return 1
    shot_changed 5-off 4-settings || return 1
    stop_app

    # The window is the same logical size on an output twice as dense.
    resize_output 2560x1600 2
    scale_start 6-hidpi "$@" --fixture --big-screen || return 1
    click_on Button Library || return 1
    wait_log "gui: route library" || return 1
    shot_changed 7-hidpi-library 6-hidpi || return 1
    stop_app

    resize_output 640x400 1
    scale_start 8-small "$@" --fixture || return 1
    stop_app
    scale_start 9-small-big "$@" --fixture --big-screen || return 1
    check "big screen changed a window with no room to grow" \
        test "$(changed "$OUT/8-small.png" "$OUT/9-small-big.png")" = 0 || return 1
    stop_app
    grep -F "gui: " "$OUT/app.log" >&2
}

# The first screens of a small window: what is wanted is listed only while it shows,
# and nothing here scrolls.
compact_screens() { # game library list command…
    local game="$1" library="$2" list="$3"
    shift 3
    start_app "$@" || return 1
    wait_log "gui: frame presented" || return 1
    wait_shown "$game" || return 1
    wait_target Button Play || return 1

    palette "go to library" "Go to Library" || return 1
    wait_log "gui: route library" || return 1
    shot_changed "$library" "$game" || return 1
    wait_target --glob Button "More pages*" || return 1
    wait_target Button "Refresh the library" || return 1
    wait_target Label "Example Quest" || return 1

    click_on Button List || return 1
    wait_target --flag selected Button List || return 1
    shot_changed "$list" "$library" || return 1
    wait_target Button "Details of Example Quest" || return 1
    stop_app
}

scenario_compact() {
    start_pointer || return 1
    start_keyboard
    resize_output 640x400 1
    compact_screens 1-game 2-library 3-list "$@" --fixture || return 1
    resize_output 1280x800 1
    compact_screens 4-game 5-library 6-list "$@" --fixture --big-screen
}

# --- the review tour ------------------------------------------------------------

# Names the tour's next screenshot TOUR_SHOT: MODE-NN-STATE, numbered as taken.
tour_next() { # state
    TOUR_N=$((TOUR_N + 1))
    TOUR_SHOT="$(printf '%s-%02d-%s' "$TOUR_MODE" "$TOUR_N" "$1")"
}

# Shoots STATE once the screen holds still. The state proves itself first with a target.
tour_shot() { # state
    tour_next "$1"
    sleep 0.3
    shot "$TOUR_SHOT"
    settle "$TOUR_SHOT"
    TOUR_LAST="$TOUR_SHOT"
}

# The screen once something has closed, for the next screenshot to differ from. Not kept.
tour_now() {
    TOUR_LAST=".after-$TOUR_N"
    sleep 0.3
    shot "$TOUR_LAST"
    settle "$TOUR_LAST"
}

# The game page's tabs, in view: a state before may have scrolled down, and in a small
# window or big screen the tabs are past the first screen, so from the top they are
# scrolled to.
tour_top() {
    page_top || return 1
    reveal Tab Overview
}

# Back to the game page from wherever a state stopped.
tour_recover() {
    local routes
    routes="$(logged "gui: route game")"
    key Escape
    key Escape
    sleep 0.5
    palette "go to example quest" "Go to Example Quest" || key Escape
    wait_log "gui: route game" $((routes + 1)) || return 1
    page_top || return 1
    wait_target Button Play || return 1
    tour_now
}

# The states. Each one starts on the game page and ends on it, its card, menu or dialog
# closed. A state that needs the page's top or its tabs scrolls to them first (`page_top`,
# `tour_top`), so none relies on where the one before left the page. A state that scrolls
# leaves the page there; `tour_recover` brings it back to the top.
# Nothing is confirmed: a card leads only to the confirmation that guards it, which is
# cancelled, and a hold is let go before its time.

tour_hover() {
    point_at Button Play || return 1
    tour_shot hover
}

tour_pressed() {
    local at
    tour_top || return 1
    at="$(target Tab Builds)" || return 1
    # shellcheck disable=SC2086 # `x y`
    swaymsg -q seat - cursor set $at
    sleep 0.2
    swaymsg -q seat - cursor press button1
    tour_shot pressed
    swaymsg -q seat - cursor release button1 # a click: the Builds tab
    wait_target --flag selected Tab Builds || return 1
    click_on Tab Overview || return 1
    wait_target --flag selected Tab Overview || return 1
    page_top || return 1
    tour_now
}

tour_focus() {
    key Tab
    wait_target --glob --flag focused "*" "*" || return 1
    tour_shot focus
}

tour_more_menu() {
    click_on Button More || return 1
    wait_target --layer popup --glob "*" "*" || return 1
    tour_shot more-menu
    key Escape
    tour_now
}

tour_account_menu() {
    local menus
    menus="$(logged "gui: account menu opened")"
    click_on Button "Account: player-one" || return 1
    wait_log "gui: account menu opened" $((menus + 1)) || return 1
    wait_target --layer popup --glob "*" "Sign out*" || return 1
    tour_shot account-menu
    key Escape
    tour_now
}

tour_palette() {
    palette_open || return 1
    tour_shot palette
    palette_type queue "Go to Queue" || return 1
    tour_shot palette-typed
    key Escape
    tour_now
}

# On the Updates route, where every built-in skin has one.
tour_inline_card() {
    local routes
    routes="$(logged "gui: route updates")"
    palette "go to updates" "Go to Updates" || return 1
    wait_log "gui: route updates" $((routes + 1)) || return 1
    reveal Button "Do: Do it?" || return 1
    tour_shot inline-plan-card
    tour_recover
}

tour_select() {
    tour_top || return 1
    reveal ComboBox Renderer || return 1
    click_on ComboBox Renderer || return 1
    wait_target --layer popup --glob "*" "*" || return 1
    tour_shot select-open
    key Escape # nothing chosen
    tour_now
}

tour_env() {
    tour_top || return 1
    local menu prompt
    tour_next env-row-menu
    menu="$TOUR_SHOT"
    tour_next env-edit-prompt
    prompt="$TOUR_SHOT"
    env_row_edit "$TOUR_LAST" "$menu" "$prompt" ".after-$TOUR_N" || return 1
    TOUR_LAST=".after-$TOUR_N"
}

tour_tab() { # tab state
    tour_top || return 1
    reveal Tab "$1" || return 1
    click_on Tab "$1" || return 1
    wait_target --flag selected Tab "$1" || return 1
    tour_shot "$2"
}
tour_tab_dlc() { tour_tab DLC tab-dlc; }
tour_tab_saves() { tour_tab "Cloud saves" tab-cloud-saves; }
tour_tab_linux() { tour_tab "Linux setup" tab-linux-setup; }
tour_tab_files() { tour_tab Files tab-files; }

tour_library() {
    local routes
    routes="$(logged "gui: route library")"
    palette "go to library" "Go to Library" || return 1
    wait_log "gui: route library" $((routes + 1)) || return 1
    wait_target --flag selected Button Grid || return 1
    tour_shot library-grid
    click_on Button List || return 1
    wait_target --flag selected Button List || return 1
    tour_shot library-list
    click_on Button Grid || return 1 # as it was
    wait_target --flag selected Button Grid || return 1
    tour_recover
}

# The saves check's way to the hold confirmation, then a hold let go half-way: the
# confirmation stays up, and is cancelled.
tour_saves() {
    local names=() state
    for state in saves-route modal-plan-card "" conflict-prompt pull-plan-card hold-confirm; do
        if [ -z "$state" ]; then names+=(".after-$TOUR_N"); continue; fi
        tour_next "$state"
        names+=("$TOUR_SHOT")
    done
    saves_to_hold "$TOUR_LAST" "${names[@]}" || return 1
    TOUR_LAST="${names[5]}"

    sleep 0.7 # a press counts once the dialog has been up
    point_at --glob --layer alert Button "Hold to Pull*" || return 1
    sleep 0.2
    swaymsg -q seat - cursor press button1
    sleep 0.3 # under half of the 1 s hold
    tour_next mid-hold
    shot "$TOUR_SHOT"
    swaymsg -q seat - cursor release button1
    TOUR_LAST="$TOUR_SHOT"
    sleep 1.5
    check "the hold was let go early but still confirmed" \
        wait_target --layer alert --glob Button "Hold to Pull*" || return 1
    key Escape
    tour_now
    tour_recover # from the saves route
}

# Remove's card, then the typed confirmation it leads to: its button disabled until the
# game's title is typed, and still disabled with part of it. Cancelled.
tour_typed() {
    local routes cards strong
    routes="$(logged "gui: route apps")" cards="$(logged "gui: dialog plan card")"
    strong="$(logged "gui: dialog destructive confirmation")"
    palette "go to installed apps" "Go to Installed apps" || return 1
    wait_log "gui: route apps" $((routes + 1)) || return 1
    reveal Button "Remove game Example Quest" || return 1
    click_on Button "Remove game Example Quest" || return 1
    wait_log "gui: dialog plan card" $((cards + 1)) || return 1
    tour_shot remove-plan-card
    sleep 0.7
    key Return # the card's confirm: only the typed confirmation follows
    wait_log "gui: dialog destructive confirmation" $((strong + 1)) || return 1
    wait_target --layer alert --flag disabled --glob Button "*" || return 1
    tour_shot typed-confirm-disabled
    sleep 0.7
    click_on --layer alert --glob TextInput "*" || return 1
    wtype -s 200 "Example" -s 200 # not the whole title
    tour_next typed-confirm-partial
    shot_changed "$TOUR_SHOT" "$TOUR_LAST" || return 1
    TOUR_LAST="$TOUR_SHOT"
    check "part of the title enabled the confirmation" \
        wait_target --layer alert --flag disabled --glob Button "*" || return 1
    key Escape
    tour_now
    tour_recover
}

TOUR_STATES="hover pressed focus more_menu account_menu palette inline_card select env
    tab_dlc tab_saves tab_linux tab_files library saves typed"

# Runs one state. One that is not reached is noted in missed.txt with the step it
# stopped at, and the tour goes on from the game page.
tour_state() { # state
    app_alive || { printf '%s: the application had ended\n' "$1" >>"$OUT/missed.txt"; return 1; }
    "tour_$1" && return 0
    local at
    at="$(cat "$OUT/.step" 2>/dev/null || echo "its start")"
    log "tour: $1 not reached, at: $at"
    printf '%s: at %s\n' "$1" "$at" >>"$OUT/missed.txt"
    tour_recover || true
}

# Every state on one skin, in the mode of COMMAND's --mode, or, given --fixture-state,
# that state's first screen.
scenario_tour() {
    local arg prev="" state=""
    TOUR_MODE="${SKIN_MODE:-dark}" TOUR_N=0
    for arg in "$@"; do
        case "$prev" in
        --mode) TOUR_MODE="$arg" ;;
        --fixture-state) state="$arg" ;;
        esac
        prev="$arg"
    done
    start_pointer || return 1
    start_keyboard
    start_app "$@" --fixture
    wait_log "gui: frame presented" || return 1
    if [ -n "$state" ]; then
        wait_shown "$TOUR_MODE-$state" || return 1
        stop_app
        return 0
    fi
    tour_next game
    wait_shown "$TOUR_SHOT" || return 1
    TOUR_LAST="$TOUR_SHOT"
    for state in $TOUR_STATES; do
        tour_state "$state" || true
    done
    stop_app
    rm -f "$OUT"/.after-*.png
    [ ! -s "$OUT/missed.txt" ]
}

# The skin's name before each screenshot of a run on a chosen skin, so that runs on
# different skins can be looked at side by side.
name_shots() {
    local png
    [ -n "$SKIN" ] || return 0
    for png in "$OUT"/*.png; do
        [ -e "$png" ] || continue
        mv -- "$png" "$OUT/$SKIN-${png##*/}"
    done
}

inside() {
    OUT="$1" SIZE="$2" RENDERER="$3" READY="$4" SCENARIO="$5" SKIN="$6"
    shift 6
    start_sway
    check_isolation
    shot blank
    local status=0
    "scenario_$SCENARIO" "$@" || status=1
    swaymsg exit >/dev/null 2>&1 || true
    wait "$SWAY_PID" 2>/dev/null || true
    name_shots
    exit "$status"
}

# --- outside ------------------------------------------------------------------

resolve_tools() {
    if [ -n "${GUI_HEADLESS_TOOLS:-}" ]; then TOOLS="$GUI_HEADLESS_TOOLS"; return 0; fi
    command -v nix >/dev/null || die "nix not found"
    TOOLS="$(nix build --no-link --print-out-paths "$REPO#gui-headless-tools")" ||
        die "couldn't build .#gui-headless-tools"
}

# Only store paths of LD_LIBRARY_PATH: whatever the host appended stays outside.
store_paths() {
    local out="" dir
    local IFS=:
    for dir in ${1:-}; do
        case "$dir" in /nix/store/*) out="${out:+$out:}$dir" ;; esac
    done
    printf '%s' "$out"
}

# Processes still carrying a run's marker.
leftovers() { # run-id
    "$TOOLS/bin/grep" -lzxF "GUI_HEADLESS_RUN=$1" /proc/[0-9]*/environ 2>/dev/null || true
}

# The path of COMMAND as the sandbox sees it. A bare name is looked up in the
# harness's tools first: the caller's PATH may lead outside what is bound.
sandbox_command() {
    local command
    case "$1" in
    */*) command="$1" ;;
    *) command="$(PATH="$TOOLS/bin:$PATH" type -P -- "$1")" || die "no such command: $1" 2 ;;
    esac
    [ -x "$command" ] || die "not a program: $1" 2
    # Not the resolved path: a multi-call binary goes by its link's name.
    command="$("$TOOLS/bin/realpath" -s -- "$command")"
    case "$command" in
    "$REPO"/* | /nix/store/*) ;;
    *) command="$("$TOOLS/bin/realpath" -- "$command")" ;;
    esac
    case "$command" in
    "$REPO"/* | /nix/store/*) printf '%s' "$command" ;;
    *) die "$1 is outside the repository and /nix: the sandbox cannot see it" 2 ;;
    esac
}

cmd_run() { # scenario [options] -- command…
    local scenario="$1"
    shift
    local renderer=auto vulkan=1 size=1280x800 ready="gui: frame presented" timeout=120 name="" skin=""
    while [ $# -gt 0 ]; do
        case "$1" in
        --renderer) renderer="${2:?}"; shift 2 ;;
        --no-vulkan) vulkan=0; shift ;;
        --size) size="${2:?}"; shift 2 ;;
        --ready) ready="${2?}"; shift 2 ;;
        --timeout) timeout="${2:?}"; shift 2 ;;
        --name) name="${2:?}"; shift 2 ;;
        --skin) skin="${2:?}"; shift 2 ;;
        --) shift; break ;;
        *) usage ;;
        esac
    done
    [ $# -gt 0 ] || usage
    case "$renderer" in auto | gpu | cpu) ;; *) usage ;; esac
    [[ "$size" =~ ^[0-9]+x[0-9]+$ ]] || usage
    [[ "$timeout" =~ ^[0-9]+$ ]] || usage
    if [ -n "$skin" ]; then
        [[ "$skin" =~ ^[a-z0-9-]+$ ]] && [ -d "$REPO/crates/gogo-skins/skins/$skin" ] ||
            die "--skin takes a built-in skin's name (crates/gogo-skins/skins/)" 2
        case "$scenario" in
        reload | inspect | idle | import | builtins) die "$scenario works on the Default skin only: no --skin" 2 ;;
        esac
    fi
    : "${name:=$scenario${skin:+-$skin}}"
    # The mode the skin draws when nothing prefers one: the first of its `modes`.
    local first_mode
    first_mode="$(sed -nE 's/^ *modes "([a-z]+)".*/\1/p' "$REPO/crates/gogo-skins/skins/${skin:-default}/skin.kdl")"
    : "${first_mode:=dark}"
    [[ "$name" =~ ^[A-Za-z0-9._-]+$ ]] || usage
    [ "$(uname -s)" = Linux ] || die "Linux only (macOS: scripts/vm-test.sh)" 2
    resolve_tools

    local icd=/dev/null
    if [ "$vulkan" = 1 ]; then
        case "${VK_DRIVER_FILES:-}" in
        /nix/store/*lvp_icd*) icd="$VK_DRIVER_FILES" ;;
        *) [ "$renderer" != gpu ] ||
            die "--renderer gpu needs software Vulkan: run under nix develop .#lavapipe" 2 ;;
        esac
    fi

    local command
    command="$(sandbox_command "$1")" || exit 2
    shift

    mkdir -p "$ROOT"
    OUT="$ROOT/$name.$$"
    rm -rf -- "$OUT"
    mkdir -p "$OUT/home"
    local id="$name.$$.$RANDOM"

    local sandbox=(--unshare-user --unshare-pid --unshare-ipc --unshare-uts --unshare-net
        --unshare-cgroup-try --die-with-parent --new-session
        --ro-bind /nix /nix --proc /proc --dev /dev --tmpfs /tmp --tmpfs /run
        --perms 0700 --dir "$RUNTIME_DIR"
        --ro-bind "$REPO/scripts" "$REPO/scripts" --bind "$OUT" "$OUT" --chdir "$OUT")
    # Never the whole repository: ignored folders in it can hold secrets.
    case "$command" in
    "$REPO"/*) sandbox+=(--ro-bind "$command" "$command") ;;
    esac
    # These checks copy the built-in skin into their output folder.
    if [ "$scenario" = reload ] || [ "$scenario" = inspect ] || [ "$scenario" = import ]; then
        local builtin="$REPO/crates/gogo-skins/skins/default"
        sandbox+=(--ro-bind "$builtin" "$builtin")
    fi
    local env=(HOME="$OUT/home" PATH="$TOOLS/bin" LANG=C.UTF-8
        XDG_RUNTIME_DIR="$RUNTIME_DIR" XDG_CONFIG_HOME="$OUT/home/config"
        XDG_CACHE_HOME="$OUT/home/cache" XDG_DATA_HOME="$OUT/home/data"
        XDG_STATE_HOME="$OUT/home/state"
        WLR_BACKENDS=headless WLR_LIBINPUT_NO_DEVICES=1 WLR_RENDERER=pixman
        WLR_RENDERER_ALLOW_SOFTWARE=1 GUI_HEADLESS_RUN="$id" SKIN_MODE="$first_mode"
        APP_LD_LIBRARY_PATH="$(store_paths "${LD_LIBRARY_PATH:-}")"
        APP_VK_DRIVER_FILES="$icd" APP_WGPU_BACKEND="${WGPU_BACKEND:-}"
        APP_RUST_LOG="${RUST_LOG:-}")

    # timeout kills bwrap, whose PID namespace takes everything in it along;
    # setpriv does the same when this script is killed outright.
    local status=0 pid
    "$TOOLS/bin/setpriv" --pdeathsig TERM -- \
        "$TOOLS/bin/timeout" --kill-after=5 "$timeout" \
        "$TOOLS/bin/env" -i "${env[@]}" \
        "$TOOLS/bin/bwrap" "${sandbox[@]}" \
        "$TOOLS/bin/bash" "$SELF" __inside "$OUT" "$size" "$renderer" "$ready" "$scenario" "$skin" "$command" "$@" \
        </dev/null &
    pid=$!
    trap 'kill -TERM "$pid" 2>/dev/null || true' INT TERM HUP
    # A trapped signal ends `wait` early; wait again for the real end.
    wait "$pid" || status=$?
    while kill -0 "$pid" 2>/dev/null; do status=0; wait "$pid" || status=$?; done
    trap - INT TERM HUP

    local left=""
    for _ in $(seq 25); do
        left="$(leftovers "$id")"
        [ -z "$left" ] && break
        sleep 0.2
    done
    if [ -n "$left" ]; then
        log "left behind: $left"
        status=3
    fi
    case "$status" in
    0) ;;
    1 | 3) ;;
    124 | 137) log "over the time limit of ${timeout} s, at: $(cat "$OUT/.step" 2>/dev/null || echo "its start")"; status=1 ;;
    *) log "the run ended with $status"; status=1 ;;
    esac
    [ "$status" = 0 ] || [ ! -f "$OUT/app.log" ] || { log "end of app.log:"; tail -n 20 "$OUT/app.log" >&2; }
    printf '%s\n' "$OUT"
    return "$status"
}

# --- self-test ----------------------------------------------------------------

st_fail() { log "self-test: $1"; ST_FAILED=1; }

cmd_self_test() {
    [ $# = 0 ] || usage
    resolve_tools
    export GUI_HEADLESS_TOOLS="$TOOLS"
    ST_FAILED=""
    local client="$REPO/scripts/linux-e2e-wayland-client.py" out status

    log "self-test: the reader of the app's list of controls"
    # The tools' python3: outside the dev shell a bare one is the host's.
    "$TOOLS/bin/python3" -I "$REPO/scripts/tests/gui-targets-test.py" ||
        st_fail "scripts/tests/gui-targets-test.py failed"

    log "self-test: a window is shown, and the host's display is not reachable"
    status=0
    # shellcheck disable=SC2016  # expanded inside the sandbox
    out="$(WAYLAND_DISPLAY=host-decoy DISPLAY=:99 GOGO_DECOY=1 PULSE_SERVER=host-decoy-pulse PIPEWIRE_REMOTE=host-decoy-pw \
        "$SELF" run --name st-window --ready "" --timeout 60 -- \
        bash -c 'env >"$GUI_OUT/env.txt"; ls -A "$1" >"$GUI_OUT/repo.txt"; exec python3 -I "$0"' \
        "$client" "$REPO" | tail -n 1)" || status=$?
    [ "$status" = 0 ] || st_fail "the window run ended with $status"
    if [ -f "$out/env.txt" ]; then
        ! grep -qE 'host-decoy|^DISPLAY=|GOGO_DECOY|^PULSE_|^PIPEWIRE_|^ALSA_' "$out/env.txt" ||
            st_fail "the host's environment reached the application"
    else
        st_fail "the application did not run"
    fi
    # The scripts, and the way to the output folder: nothing else.
    [ "$(cat "$out/repo.txt" 2>/dev/null)" = "scripts
target" ] || st_fail "more of the repository than scripts/ is visible"
    if [ -f "$out/frame.png" ]; then
        # The client draws white: most of the screen changed.
        "$TOOLS/bin/python3" -I "$HELPER" image "$out/frame.png" |
            "$TOOLS/bin/python3" -I -c 'import json,sys; sys.exit(json.load(sys.stdin)["nonblack_pct"] < 90)' ||
            st_fail "the screenshot does not show the window"
    else
        st_fail "no screenshot"
    fi

    log "self-test: an application that ends before showing fails the run"
    status=0
    "$SELF" run --name st-early --ready "" --timeout 60 -- true >/dev/null || status=$?
    [ "$status" = 1 ] || st_fail "an early exit gave $status, not 1"

    log "self-test: the time limit ends a run, with nothing left behind"
    status=0
    "$SELF" run --name st-timeout --timeout 6 -- sleep 600 >/dev/null || status=$?
    [ "$status" = 1 ] || st_fail "a timeout gave $status, not 1"

    log "self-test: a signal ends a run, with nothing left behind"
    # Background jobs ignore SIGINT unless told otherwise.
    env --default-signal=INT,TERM "$SELF" run --name st-signal --timeout 60 -- sleep 600 \
        >"$ROOT/st-signal.out" 2>"$ROOT/st-signal.err" &
    local run=$!
    for _ in $(seq 100); do
        [ -e "$ROOT/st-signal.$run/app.log" ] && break
        sleep 0.2
    done
    [ -e "$ROOT/st-signal.$run/app.log" ] || st_fail "the run never started"
    local start=$SECONDS
    kill -TERM "$run" 2>/dev/null || true
    status=0
    wait "$run" || status=$?
    [ "$status" = 1 ] || st_fail "a signalled run gave $status, not 1"
    [ $((SECONDS - start)) -lt 30 ] || st_fail "the signal did not end the run"
    ! grep -q "left behind" "$ROOT/st-signal.err" || st_fail "processes were left behind"
    rm -f "$ROOT/st-signal.out" "$ROOT/st-signal.err"

    log "self-test: a program the sandbox cannot see is refused"
    status=0
    "$SELF" run --name st-outside -- /nonexistent >/dev/null 2>&1 || status=$?
    [ "$status" = 2 ] || st_fail "a missing program gave $status, not 2"

    log "self-test: gpu without software Vulkan is refused"
    status=0
    VK_DRIVER_FILES="" "$SELF" run --renderer gpu -- true >/dev/null 2>&1 || status=$?
    [ "$status" = 2 ] || st_fail "--renderer gpu without lavapipe gave $status, not 2"

    [ -z "$ST_FAILED" ] || die "self-test: FAILED" 1
    log "self-test: all passed"
}

# --- ci -----------------------------------------------------------------------

# The checks of a shard. The three take about as long as each other: put a new one in
# the shortest. CHECK:SKIN is CHECK on that built-in skin; input, saves, account, env,
# scale, compact and mode run on each.
ci_checks() { # shard
    case "$1" in
    1) echo self-test reload input inspect env idle saves account fallback compact ;;
    2) echo import builtins scale mode input:instrument env:instrument saves:instrument \
        compact:instrument ;;
    3) echo scale:instrument mode:instrument account:instrument input:slab env:slab scale:slab \
        mode:slab saves:slab account:slab compact:slab ;;
    esac
}

# Runs one run of `run`'s kind and requires the application to have drawn with RENDERER.
ci_drawn_with() { # renderer args…
    local renderer="$1" out status=0
    shift
    out="$("$SELF" "$@")" || status=$?
    printf '%s\n' "$out"
    [ "$status" = 0 ] || return "$status"
    grep -F "renderer=$renderer" "$(tail -n 1 <<<"$out")/app.log" ||
        { log "the application did not draw with the $renderer renderer"; return 1; }
}

# errexit is off in here (the caller tests the status): every step returns itself.
ci_check() { # check[:skin] gogo-gui
    local check="${1%%:*}" gui="$2" renderer skin=()
    case "$1" in
    input:* | scale:* | mode:* | saves:* | account:* | env:* | compact:*) skin=(--skin "${1#*:}") ;;
    *:*) log "no such check: $1"; return 2 ;;
    esac
    case "$check" in
    self-test) "$SELF" self-test ;;
    reload | idle | inspect)
        for renderer in gpu cpu; do
            ci_drawn_with "$renderer" "$check" --renderer "$renderer" \
                --name "$check-$renderer" -- "$gui" || return
        done
        ;;
    # It takes about 90 s on a normal runner: leave it room on a slow one.
    input) "$SELF" input "${skin[@]}" --timeout 180 -- "$gui" ;;
    scale | mode | saves | account | compact) "$SELF" "$check" "${skin[@]}" -- "$gui" ;;
    import | builtins) "$SELF" "$check" -- "$gui" ;;
    # It waits out a 30 s reveal: leave it room on a slow runner.
    env) "$SELF" env "${skin[@]}" --size 1600x1000 --timeout 180 -- "$gui" ;;
    # Without a Vulkan driver the CPU renderer takes over.
    fallback) ci_drawn_with cpu run --no-vulkan --name fallback -- "$gui" --fixture ;;
    *) log "no such check: $check"; return 2 ;;
    esac
}

cmd_ci() {
    local shards="1 2 3"
    while [ $# -gt 0 ]; do
        case "$1" in
        --shard)
            case "${2:-}" in
            1/3 | 2/3 | 3/3) shards="${2%/3}" ;;
            *) usage ;;
            esac
            shift 2
            ;;
        --) shift; break ;;
        *) usage ;;
        esac
    done
    [ $# = 1 ] || usage
    local gui="$1"
    [ -x "$gui" ] || die "not a program: $gui" 2
    resolve_tools
    export GUI_HEADLESS_TOOLS="$TOOLS"
    trap 'exit 130' INT TERM HUP

    local shard check status start results=() failed=()
    for shard in $shards; do
        for check in $(ci_checks "$shard"); do
            [ -z "${GITHUB_ACTIONS:-}" ] || echo "::group::$check"
            log "ci: $check"
            start=$SECONDS status=0
            ci_check "$check" "$gui" || status=$?
            [ -z "${GITHUB_ACTIONS:-}" ] || echo "::endgroup::"
            if [ "$status" = 0 ]; then
                results+=("ok      $check ($((SECONDS - start)) s)")
            else
                results+=("FAILED  $check ($((SECONDS - start)) s, exit $status)")
                failed+=("$check")
                # Outside the closed group, so the log shows it unfolded.
                [ -z "${GITHUB_ACTIONS:-}" ] || echo "::error::gui-headless: $check failed (exit $status)"
                log "ci: $check FAILED (exit $status)"
            fi
        done
    done

    log "ci: summary"
    local line
    for line in "${results[@]}"; do log "  $line"; done
    [ "${#failed[@]}" = 0 ] || die "ci: failed: ${failed[*]}" 1
    log "ci: all passed"
}

# --- tour -----------------------------------------------------------------------

# The fixture states the tour shows, one start each, on the route each opens.
TOUR_FIXTURE_STATES="empty signed-out loading error long"

# One run of the tour, as its own `run`: a failure stops only that one. Adds a line to
# TOUR_RESULTS, the run's folder to TOUR_DIRS and its name to TOUR_FAILED if it failed.
tour_one() { # name run-options… -- command…
    local name="$1" out status=0 start=$SECONDS dir shots missed=""
    shift
    log "tour: $name"
    out="$("$SELF" tour-run --name "$name" "$@")" || status=$?
    dir="$(tail -n 1 <<<"$out")"
    shots=0
    if [ -d "$dir" ]; then
        TOUR_DIRS+=("$dir")
        shots="$(find "$dir" -maxdepth 1 -name '*.png' ! -name '*-blank.png' ! -name 'blank.png' | wc -l)"
        [ ! -s "$dir/missed.txt" ] || missed="; not reached: $(cut -d: -f1 "$dir/missed.txt" | paste -sd ' ')"
    fi
    if [ "$status" = 0 ]; then
        TOUR_RESULTS+=("ok      $name ($((SECONDS - start)) s, $shots screenshots)")
    else
        TOUR_RESULTS+=("FAILED  $name ($((SECONDS - start)) s, $shots screenshots, exit $status$missed)")
        TOUR_FAILED+=("$name")
    fi
}

cmd_tour() {
    local skins="default instrument slab" modes="dark light" states=1 size="" big=0
    while [ $# -gt 0 ]; do
        case "$1" in
        --skin) skins="${2:?}"; shift 2 ;;
        --mode)
            case "${2:-}" in dark | light) modes="$2" ;; *) usage ;; esac
            shift 2
            ;;
        --size)
            [[ "${2:-}" =~ ^[0-9]+x[0-9]+$ ]] || usage
            size="$2"
            shift 2
            ;;
        --big-screen) big=1; shift ;;
        --no-states) states=0; shift ;;
        --) shift; break ;;
        *) usage ;;
        esac
    done
    [ $# = 1 ] || usage
    local gui="$1"
    [ -x "$gui" ] || die "not a program: $gui" 2
    resolve_tools
    export GUI_HEADLESS_TOOLS="$TOOLS"
    trap 'exit 130' INT TERM HUP

    TOUR_RESULTS=() TOUR_DIRS=() TOUR_FAILED=()
    # What each run is told, and what its name says of it.
    local run=() app=() tag=""
    [ -z "$size" ] || { run+=(--size "$size"); tag="-$size"; }
    [ "$big" = 0 ] || { app+=(--big-screen); tag="$tag-big"; }
    local skin mode state
    for skin in $skins; do
        for mode in $modes; do
            # Over 25 screenshots, each held until the screen is still: about 90 s for a
            # debug build drawing in software, and a state not reached adds its bounded
            # waits (about half a minute each, at most). Well past run's 120 s.
            tour_one "tour-$skin-$mode$tag" --skin "$skin" --timeout 420 "${run[@]}" -- \
                "$gui" --mode "$mode" "${app[@]}"
            [ "$states" = 1 ] || continue
            for state in $TOUR_FIXTURE_STATES; do
                tour_one "tour-$skin-$mode-$state$tag" --skin "$skin" --timeout 90 "${run[@]}" -- \
                    "$gui" --fixture-state "$state" --mode "$mode" "${app[@]}"
            done
        done
    done

    log "tour: summary"
    local line
    for line in "${TOUR_RESULTS[@]}"; do log "  $line"; done
    log "tour: screenshots in"
    for line in "${TOUR_DIRS[@]}"; do log "  ${line#"$REPO"/}"; done
    [ "${#TOUR_FAILED[@]}" = 0 ] || die "tour: failed: ${TOUR_FAILED[*]}" 1
    log "tour: all reached"
}

# ------------------------------------------------------------------------------

[ $# -ge 1 ] || usage
cmd="$1"
shift
case "$cmd" in
run | reload | input | idle | inspect | import | builtins | scale | compact | mode | env | saves | account) cmd_run "$cmd" "$@" ;;
self-test) cmd_self_test "$@" ;;
ci) cmd_ci "$@" ;;
tour) cmd_tour "$@" ;;
tour-run) cmd_run tour "$@" ;;
__inside) inside "$@" ;;
-h | --help | help) usage ;;
*) log "unknown command: $cmd"; usage ;;
esac
