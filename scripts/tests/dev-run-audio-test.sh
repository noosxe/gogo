#!/usr/bin/env bash
# scripts/dev-run.sh guards test binaries from the real sound devices and leaves
# other binaries alone (#1056). Run: scripts/tests/dev-run-audio-test.sh
set -euo pipefail
REPO="$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)"
tmp="$(mktemp -d "${TMPDIR:-/tmp}/dev-run-audio.XXXXXX")"
trap 'rm -rf "$tmp"' EXIT
mkdir -p "$tmp/target/debug/deps" "$tmp/target/debug/build/c/h/out" "$tmp/target/debug/odd" \
    "$tmp/target/debug/examples" "$tmp/target/x86_64-unknown-linux-gnu/debug/deps"
printf '#!/usr/bin/env sh\nenv\n' >"$tmp/target/debug/deps/fake-test"
printf '#!/usr/bin/env sh\nenv\n' >"$tmp/target/debug/fake-app"
printf '#!/usr/bin/env sh\nenv\n' >"$tmp/target/debug/build/c/h/out/fake-test"
printf '#!/usr/bin/env sh\nenv\n' >"$tmp/target/debug/odd/fake-test"
printf '#!/usr/bin/env sh\nenv\n' >"$tmp/target/debug/examples/fake-test"
printf '#!/usr/bin/env sh\nenv\n' >"$tmp/target/x86_64-unknown-linux-gnu/debug/fake-app"
chmod +x "$tmp/target/debug/examples/fake-test" "$tmp/target/x86_64-unknown-linux-gnu/debug/fake-app"
chmod +x "$tmp/target/debug/deps/fake-test" "$tmp/target/debug/fake-app" \
    "$tmp/target/debug/build/c/h/out/fake-test" "$tmp/target/debug/odd/fake-test"
fail=0
host=(PULSE_SERVER=unix:/host/pulse/native PIPEWIRE_REMOTE=/host/pipewire-0)

# Test binaries: the pre-1.100 layout, Cargo 1.100's, an example and an unknown one (fail closed).
for bin in deps/fake-test build/c/h/out/fake-test examples/fake-test odd/fake-test; do
    t="$(env "${host[@]}" "$REPO/scripts/dev-run.sh" "$tmp/target/debug/$bin")"
    for want in GOGO_TEST_AUDIO_GUARD=1 'PULSE_SERVER=unix:/nonexistent/' 'PIPEWIRE_REMOTE=/nonexistent/' \
        SDL_AUDIODRIVER=dummy SDL_AUDIO_DRIVER=dummy JACK_NO_START_SERVER=1 ALSOFT_DRIVERS=null AUDIODEV=null "PULSE_CLIENTCONFIG=$REPO/scripts/test-audio/pulse-client.conf" \
        "ALSA_CONFIG_PATH=$REPO/scripts/test-audio/asound.conf"; do
        grep -q "^$want" <<<"$t" || { echo "test binary $bin lacks $want" >&2; fail=1; }
    done
    ! grep -q '/host/' <<<"$t" || { echo "the host's sound server reached a test binary ($bin)" >&2; fail=1; }
done

a="$(env "${host[@]}" "$REPO/scripts/dev-run.sh" "$tmp/target/debug/fake-app")"
grep -q '^PULSE_SERVER=unix:/host/pulse/native' <<<"$a" || { echo "a non-test binary lost its audio" >&2; fail=1; }
! grep -q GOGO_TEST_AUDIO_GUARD <<<"$a" || { echo "a non-test binary got the guard" >&2; fail=1; }
# `cargo run --target <triple>`: the profile directory moves under the triple, still beside deps/.
a="$(env "${host[@]}" "$REPO/scripts/dev-run.sh" "$tmp/target/x86_64-unknown-linux-gnu/debug/fake-app")"
grep -q '^PULSE_SERVER=unix:/host/pulse/native' <<<"$a" || { echo "a --target binary lost its audio" >&2; fail=1; }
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
