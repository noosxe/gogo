#!/usr/bin/env bash
# scripts/dev-run.sh guards test binaries from the real sound devices and leaves
# other binaries alone (#1056). It signs only the cargo run binary, never a test
# binary (#1161). Run: scripts/tests/dev-run-audio-test.sh
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/dev-run-audio.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
# target/: the pre-1.100 layout, whose profile directory holds deps/ and .cargo-lock.
# target100/: Cargo 1.100's, with no deps/ at all and both lock files.
# lock/, artifact-lock/: a profile directory with only one of the two lock files.
# nolock/: a binary beside deps/ but outside any profile directory Cargo marked.
mkdir -p "$tmp/target/debug/deps" "$tmp/target/debug/build/c/h/out" "$tmp/target/debug/odd" \
    "$tmp/target/debug/examples" "$tmp/target/x86_64-unknown-linux-gnu/debug/deps" \
    "$tmp/target100/debug/build/c/h/out" "$tmp/lock/debug" "$tmp/artifact-lock/debug" \
    "$tmp/nolock/debug/deps" "$tmp/bin"
touch "$tmp/target/debug/.cargo-lock" "$tmp/target/x86_64-unknown-linux-gnu/debug/.cargo-lock" \
    "$tmp/target100/debug/.cargo-lock" "$tmp/target100/debug/.cargo-artifact-lock" \
    "$tmp/lock/debug/.cargo-lock" "$tmp/artifact-lock/debug/.cargo-artifact-lock"
for f in target/debug/deps/fake-test target/debug/fake-app target/debug/build/c/h/out/fake-test \
    target/debug/odd/fake-test target/debug/examples/fake-test \
    target/x86_64-unknown-linux-gnu/debug/fake-app target100/debug/fake-app \
    target100/debug/build/c/h/out/fake-test lock/debug/fake-app artifact-lock/debug/fake-app \
    nolock/debug/fake-app; do
    printf '#!/usr/bin/env sh\nenv\n' >"$tmp/$f"
    chmod +x "$tmp/$f"
done
# The signing branch runs wherever a codesign is on PATH, so a stub that only records its
# arguments covers it on every platform and keeps the real codesign off these fixtures.
# The identity is set, so the runner never asks `security` for one.
printf '#!/usr/bin/env sh\nprintf "%%s\\n" "$*" >>"%s/codesign.log"\n' "$tmp" >"$tmp/bin/codesign"
chmod +x "$tmp/bin/codesign"
: >"$tmp/codesign.log"
export PATH="$tmp/bin:$PATH" GOGO_CODESIGN_IDENTITY=dev-run-test
fail=0
host=(PULSE_SERVER=unix:/host/pulse/native PIPEWIRE_REMOTE=/host/pipewire-0)

# Test binaries: the pre-1.100 layout, Cargo 1.100's, examples and unknown ones (fail closed).
for bin in target/debug/deps/fake-test target/debug/build/c/h/out/fake-test \
    target/debug/examples/fake-test target/debug/odd/fake-test \
    target100/debug/build/c/h/out/fake-test nolock/debug/fake-app; do
    t="$(env "${host[@]}" "$REPO/scripts/dev-run.sh" "$tmp/$bin")"
    for want in GOGO_TEST_AUDIO_GUARD=1 'PULSE_SERVER=unix:/nonexistent/' 'PIPEWIRE_REMOTE=/nonexistent/' \
        SDL_AUDIODRIVER=dummy SDL_AUDIO_DRIVER=dummy JACK_NO_START_SERVER=1 ALSOFT_DRIVERS=null AUDIODEV=null "PULSE_CLIENTCONFIG=$REPO/scripts/test-audio/pulse-client.conf" \
        "ALSA_CONFIG_PATH=$REPO/scripts/test-audio/asound.conf"; do
        grep -q "^$want" <<<"$t" || { echo "test binary $bin lacks $want" >&2; fail=1; }
    done
    ! grep -q '/host/' <<<"$t" || { echo "the host's sound server reached a test binary ($bin)" >&2; fail=1; }
    ! grep -qF "$tmp/$bin" "$tmp/codesign.log" || { echo "test binary $bin was signed" >&2; fail=1; }
done

# `cargo run` binaries keep their audio and get signed: the pre-1.100 layout, Cargo 1.100's
# (no deps/, #1161), either lock file alone, and `--target <triple>`, where the profile
# directory moves under the triple.
for bin in target/debug/fake-app target100/debug/fake-app lock/debug/fake-app \
    artifact-lock/debug/fake-app target/x86_64-unknown-linux-gnu/debug/fake-app; do
    a="$(env "${host[@]}" "$REPO/scripts/dev-run.sh" "$tmp/$bin")"
    grep -q '^PULSE_SERVER=unix:/host/pulse/native' <<<"$a" || { echo "the cargo run binary $bin lost its audio" >&2; fail=1; }
    ! grep -q GOGO_TEST_AUDIO_GUARD <<<"$a" || { echo "the cargo run binary $bin got the guard" >&2; fail=1; }
    grep -qxF -- "--force --sign dev-run-test $tmp/$bin" "$tmp/codesign.log" \
        || { echo "the cargo run binary $bin was not signed" >&2; fail=1; }
done
# Fail closed: a broken env.sh stops the run before the binary starts.
mkdir -p "$tmp/closed/scripts/test-audio"
cp "$REPO/scripts/dev-run.sh" "$tmp/closed/scripts/"
printf '#!/usr/bin/env sh\nexit 1\n' >"$tmp/closed/scripts/test-audio/env.sh"
chmod +x "$tmp/closed/scripts/test-audio/env.sh"
printf '#!/usr/bin/env sh\necho RAN\n' >"$tmp/target/debug/deps/marker-test"
chmod +x "$tmp/target/debug/deps/marker-test"
if c="$("$tmp/closed/scripts/dev-run.sh" "$tmp/target/debug/deps/marker-test" 2>/dev/null)"; then
    echo "the runner went on after a failing env.sh" >&2; fail=1
fi
! grep -q RAN <<<"$c" || { echo "the binary ran after a failing env.sh" >&2; fail=1; }
exit "$fail"
