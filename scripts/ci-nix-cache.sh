#!/usr/bin/env bash
# CI's private Nix binary cache, an S3-compatible bucket (docs/design/08 §6).
#
# Usage: scripts/ci-nix-cache.sh setup
#          Make the Nix daemon substitute from the cache.
#        scripts/ci-nix-cache.sh push SET
#          Sign and upload what this machine has of SET's flake outputs.
#        scripts/ci-nix-cache.sh check SET
#          Fail unless every flake output SET names evaluates. No secrets.
#        SET: gogo-gui, gogo-gui-fixture, gogo-linux-app or linux-e2e.
#
# Everything comes from the environment, and `setup` and `push` do nothing
# where their variables are unset (forks, Dependabot, before the secrets
# exist). The cache is an optimization: no failure of it fails the job.
#
#   both:  NIX_CACHE_R2_BUCKET, NIX_CACHE_R2_ENDPOINT
#   setup: NIX_CACHE_R2_READ_ACCESS_KEY_ID, NIX_CACHE_R2_READ_SECRET_ACCESS_KEY,
#          NIX_CACHE_PUBLIC_KEY
#   push:  NIX_CACHE_R2_WRITE_ACCESS_KEY_ID, NIX_CACHE_R2_WRITE_SECRET_ACCESS_KEY,
#          NIX_CACHE_SIGNING_KEY
#
# Never `set -x` here, and no secret goes on a command line.
set -euo pipefail

usage="usage: ci-nix-cache.sh setup | push SET | check SET"

# What Determinate Nix includes from its own nix.conf, and its daemon's unit.
nix_conf=/etc/nix/nix.custom.conf
nix_conf_backup=/etc/nix/nix.custom.conf.before-cache
daemon=nix-daemon.service
dropin_dir=/etc/systemd/system/$daemon.d
credentials=/root/.aws/credentials

# The flake outputs a job uploads, one per line.
attrs_of() {
    case $1 in
        gogo-gui | gogo-gui-fixture)
            printf '%s\n' ".#$1" ".#$1.cargoArtifacts" ".#$1.cargoVendorDir"
            ;;
        gogo-linux-app)
            # Not the wrapper itself: its closure is the Steam runtime env,
            # which is cache.nixos.org's and cheap to assemble.
            printf '%s\n' .#gogo-linux-app.unwrapped \
                .#gogo-linux-app.unwrapped.cargoArtifacts \
                .#gogo-linux-app.unwrapped.cargoVendorDir \
                .#comet .#comet.cargoDeps
            ;;
        linux-e2e) echo .#linux-e2e-tools ;;
        *)
            echo "$usage" >&2
            return 2
            ;;
    esac
}

# The names among "$@" whose variable is empty.
unset_among() {
    local name missing=()
    for name in "$@"; do
        [ -n "${!name:-}" ] || missing+=("$name")
    done
    echo "${missing[*]-}"
}

store_url() {
    echo "s3://$NIX_CACHE_R2_BUCKET?endpoint=$NIX_CACHE_R2_ENDPOINT&region=auto"
}

# nix with the write credentials, in this process only, for at most $1 seconds.
write_nix() {
    local limit=$1
    shift
    AWS_ACCESS_KEY_ID=$NIX_CACHE_R2_WRITE_ACCESS_KEY_ID \
        AWS_SECRET_ACCESS_KEY=$NIX_CACHE_R2_WRITE_SECRET_ACCESS_KEY \
        timeout "$limit" nix "$@" --option connect-timeout 5
}

# The daemon answers after a restart (this also wakes its socket).
restart_daemon() {
    sudo systemctl daemon-reload &&
        sudo timeout 90 systemctl restart "$daemon" &&
        timeout 60 nix store info --store daemon >/dev/null
}

# Every step chained: `set -e` is off in a function called as a condition.
configure_daemon() {
    # Substitution happens in the daemon, as root: its credentials are a file
    # only root reads.
    sudo install -d -m 700 "${credentials%/*}" &&
        printf '[nix-cache]\naws_access_key_id=%s\naws_secret_access_key=%s\n' \
            "$NIX_CACHE_R2_READ_ACCESS_KEY_ID" "$NIX_CACHE_R2_READ_SECRET_ACCESS_KEY" |
        sudo sh -c "umask 077 && cat >$credentials" &&
        sudo install -d "$dropin_dir" &&
        printf '[Service]\nEnvironment=HOME=/root AWS_SHARED_CREDENTIALS_FILE=%s\n' "$credentials" |
        sudo tee "$dropin_dir/nix-cache.conf" >/dev/null &&
        sudo cp -p "$nix_conf" "$nix_conf_backup" &&
        # priority=50: after cache.nixos.org (40). fallback: a path the cache
        # can't deliver is built instead.
        printf '%s\n' \
            "extra-substituters = $(store_url)&profile=nix-cache&priority=50" \
            "extra-trusted-public-keys = $NIX_CACHE_PUBLIC_KEY" \
            "connect-timeout = 5" \
            "fallback = true" |
        sudo tee -a "$nix_conf" >/dev/null &&
        restart_daemon &&
        reads_custom_conf
}

# Nix really takes its settings from the file just appended to.
reads_custom_conf() {
    local substituters
    substituters=$(nix config show substituters) &&
        [[ $substituters == *"priority=50"* ]]
}

# Back to how the runner was.
revert_daemon() {
    sudo rm -f "$dropin_dir/nix-cache.conf" "$credentials"
    if sudo test -f "$nix_conf_backup"; then
        sudo mv -f "$nix_conf_backup" "$nix_conf"
    fi
    restart_daemon
}

setup() {
    local missing
    missing=$(unset_among NIX_CACHE_R2_BUCKET NIX_CACHE_R2_ENDPOINT \
        NIX_CACHE_R2_READ_ACCESS_KEY_ID NIX_CACHE_R2_READ_SECRET_ACCESS_KEY \
        NIX_CACHE_PUBLIC_KEY)
    if [ -n "$missing" ]; then
        echo "::notice::No Nix binary cache, building without it (unset: $missing)"
        return 0
    fi

    # Opening the store for writing creates its `nix-cache-info` object if it
    # is gone (a new bucket, or the bucket's expiry rule). Readers can't, and
    # skip a cache without it.
    if [ -z "$(unset_among NIX_CACHE_R2_WRITE_ACCESS_KEY_ID NIX_CACHE_R2_WRITE_SECRET_ACCESS_KEY)" ]; then
        write_nix 60 store info --store "$(store_url)" >/dev/null ||
            echo "::warning::Could not open the Nix binary cache for writing"
    fi

    if configure_daemon; then
        echo "Nix binary cache configured"
    else
        echo "::warning::Could not configure the Nix binary cache, building without it"
        revert_daemon || echo "::warning::The Nix daemon did not come back cleanly"
    fi
}

push() {
    local attrs missing
    attrs=$(attrs_of "${1:-}") || exit 2
    missing=$(unset_among NIX_CACHE_R2_BUCKET NIX_CACHE_R2_ENDPOINT \
        NIX_CACHE_R2_WRITE_ACCESS_KEY_ID NIX_CACHE_R2_WRITE_SECRET_ACCESS_KEY \
        NIX_CACHE_SIGNING_KEY)
    if [ -n "$missing" ]; then
        # With a bucket configured, a missing write secret is a mistake.
        local level=notice
        [ -z "${NIX_CACHE_R2_BUCKET:-}" ] || level=warning
        echo "::$level::Not uploading to the Nix binary cache (unset: $missing)"
        return 0
    fi

    # Only what is in the local store: what was substituted whole never
    # needed its build inputs, and uploading must not build or fetch them.
    local attr path paths=()
    for attr in $attrs; do
        if ! path=$(nix eval --raw "$attr.outPath"); then
            echo "::warning::Nix binary cache: could not evaluate $attr"
        elif nix path-info "$path" >/dev/null 2>&1; then
            paths+=("$path")
        else
            echo "Not in the local store, skipping: $attr"
        fi
    done
    [ ${#paths[@]} -gt 0 ] || return 0

    # Not local: the trap runs after the function returned.
    key_file=$(mktemp "${RUNNER_TEMP:?}/nix-cache-key.XXXXXX")
    trap 'rm -f "$key_file"' EXIT
    printf '%s\n' "$NIX_CACHE_SIGNING_KEY" >"$key_file"

    # With each path goes its closure; what the cache already has is skipped.
    write_nix 900 copy --to "$(store_url)&compression=zstd&secret-key=$key_file" "${paths[@]}" ||
        echo "::warning::Upload to the Nix binary cache failed"
}

check() {
    local attrs attr failed=0
    attrs=$(attrs_of "${1:-}") || exit 2
    for attr in $attrs; do
        if nix eval --raw "$attr.outPath" >/dev/null; then
            echo "ok    $attr"
        else
            echo "::error::Nix binary cache: $attr, in the upload list of '$1', does not evaluate"
            failed=1
        fi
    done
    return "$failed"
}

command=${1:-}
[ $# -eq 0 ] || shift
case $command in
    setup) setup ;;
    push) push "$@" ;;
    check) check "$@" ;;
    *)
        echo "$usage" >&2
        exit 2
        ;;
esac
