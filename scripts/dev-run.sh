#!/usr/bin/env sh
# cargo `runner` for local development: on macOS re-sign the binary with a
# STABLE identity, then exec it as-is. Test binaries also get the no-audio
# guard env (scripts/test-audio/env.sh, #1056).
#
# Where it is the runner: `aarch64-apple-darwin` and `x86_64-apple-darwin` (signing) and Linux (guard
# only, no signing), see .cargo/config.toml. On macOS the guard env is exported
# but CoreAudio ignores it (#1057); other targets have no runner.
#
# Why: cargo debug builds carry an ad-hoc signature whose hash changes on every
# rebuild, so the macOS keychain treats each rebuilt binary as a brand-new app
# and re-prompts for authorization on every gogo command (live finding,
# 2026-10-10: five prompts after five rebuilds). Signing with a persistent
# identity — the Apple Development certificate from your keychain by default,
# overridable via GOGO_CODESIGN_IDENTITY — lets the keychain ACL match the
# certificate instead of the per-build hash, so a single "Always Allow"
# survives rebuilds.
#
# Best-effort by design: no identity found (Linux, CI, fresh machine) or a
# failing codesign never blocks the run — we just exec unsigned like before.
set -eu
BIN="$1"; shift

# What is a test binary? Test binaries live in target/<profile>/deps/ up to
# Cargo 1.99 and in target/<profile>/build/<crate>/<hash>/out/ from Cargo 1.100;
# both are matched by path. The binary `cargo run` executes sits directly in
# the profile directory (target/<profile>/<name>, or
# target/<triple>/<profile>/<name>), which Cargo marks with its lock file:
# `.cargo-lock` in every layout, `.cargo-artifact-lock` from Cargo 1.100. Only
# that binary counts as the app. Cargo 1.100 no longer creates deps/, so the
# profile directory can't be recognized by a deps/ sibling any more.
#
# Anything else is treated as a test binary, so the check fails closed: a future
# layout change makes a test binary silent, never loud. `cargo run --example`
# (examples/ has no lock file) is silenced and, on macOS, not re-signed. That is
# deliberate: it errs toward silence.
BIN_DIR="$(dirname "$BIN")"
case "$BIN" in
    # The patterns match the full path: a checkout or CARGO_TARGET_DIR under a
    # directory named deps or build/<x>/out makes the cargo run binary a test
    # binary too. That is accepted, because it fails closed.
    */deps/*|*/build/*/out/*) is_test=1 ;;
    *)  if [ -e "$BIN_DIR/.cargo-lock" ] || [ -e "$BIN_DIR/.cargo-artifact-lock" ]; then
            is_test=0
        else
            is_test=1
        fi ;;
esac
if [ "$is_test" = 1 ]; then
    # Never re-sign test binaries: cargo-nextest runs ONE process per test,
    # re-invoking this runner each time, and codesigning a file that backs a
    # still-running process makes the kernel SIGKILL that process (found live
    # 2026-10-11: escalating SIGKILL test failures). Tests never touch the
    # keychain (GOGO_HOME isolation), so they need no stable identity.
    #
    # Test runs never reach the real sound devices (#1056): the guard env points
    # sound at a dead server and null devices, on Linux and macOS alike.
    AUDIO_DIR="$(cd "$(dirname "$0")" && pwd)/test-audio"
    # Captured first: a failing env.sh inside the heredoc would not stop the run.
    audio_env="$("$AUDIO_DIR/env.sh" "$AUDIO_DIR")" || exit 1
    # shellcheck disable=SC2163  # kv is KEY=VALUE
    while IFS= read -r kv; do export "$kv"; done <<EOF
$audio_env
EOF
    exec "$BIN" "$@"
fi

if command -v codesign >/dev/null 2>&1; then
    IDENT="${GOGO_CODESIGN_IDENTITY:-}"
    if [ -z "$IDENT" ]; then
        IDENT=$(security find-identity -v -p codesigning 2>/dev/null \
            | sed -n 's/^[[:space:]]*[0-9]*) [0-9A-F]* "\(.*\)"$/\1/p' \
            | head -1)
    fi
    if [ -n "$IDENT" ]; then
        if ! codesign --force --sign "$IDENT" "$BIN" >/dev/null 2>&1; then
            echo "dev-run: codesign failed — running unsigned (expect keychain prompts)" >&2
        fi
    fi
fi

exec "$BIN" "$@"
