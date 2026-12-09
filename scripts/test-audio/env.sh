#!/usr/bin/env sh
# The environment that keeps a test run off the real sound devices (#1056).
# Prints KEY=VALUE lines for the caller to export; used by scripts/dev-run.sh
# (cargo test, cargo nextest run) and scripts/linux-e2e.sh (build phase).
#
# Usage: env.sh <dir holding pulse-client.conf and asound.conf>
#
# Every value points at nothing: a dead socket, or a null device. libpulse
# neither autospawns nor falls back to the host's /etc/pulse/client.conf.
# SDL2 and SDL3 name their driver variable differently (SDL_AUDIODRIVER,
# SDL_AUDIO_DRIVER); JACK is told not to start a server, OpenAL to use null.
set -eu
DIR="${1:?usage: env.sh <conf dir>}"
cat <<VARS
PULSE_SERVER=unix:/nonexistent/gogo-test-no-audio/native
PULSE_CLIENTCONFIG=$DIR/pulse-client.conf
PIPEWIRE_REMOTE=/nonexistent/gogo-test-no-audio/pipewire-0
ALSA_CONFIG_PATH=$DIR/asound.conf
SDL_AUDIODRIVER=dummy
SDL_AUDIO_DRIVER=dummy
JACK_NO_START_SERVER=1
JACK_DEFAULT_SERVER=gogo-test-no-audio
ALSOFT_DRIVERS=null
AUDIODEV=null
GOGO_TEST_AUDIO_GUARD=1
VARS
