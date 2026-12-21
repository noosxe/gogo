#!/usr/bin/env bash
# CI helper for the snapshots-btrfs job (design 20 §10.3): make a 1 GiB btrfs
# image, loop-mount it with sudo (optionally with user_subvol_rm_allowed),
# chown it to the current user and run the btrfs tests unprivileged on it.
# Usage: scripts/ci-btrfs-tests.sh plain|rm-allowed
set -euo pipefail

mode=${1:?usage: ci-btrfs-tests.sh plain|rm-allowed}
# Not /tmp outside CI: the build test runs a game's tools through umu, whose
# container has a private /tmp, and gogo refuses it.
tmp=${RUNNER_TEMP:-$PWD/target}
mkdir -p "$tmp"
img=$(mktemp -u "$tmp/gogo-btrfs-XXXXXX.img")
mnt=$(mktemp -d "$tmp/gogo-btrfs-mnt-XXXXXX")
opts=loop
extra=()
case $mode in
  plain) ;;
  rm-allowed)
    opts=loop,user_subvol_rm_allowed
    extra=(GOGO_TEST_BTRFS_IOCTL_ALLOWED=1)
    ;;
  *) echo "unknown mode: $mode" >&2; exit 2 ;;
esac

cleanup() {
  sudo umount "$mnt" 2>/dev/null || true
  rm -f "$img"
  rmdir "$mnt" 2>/dev/null || true
}
trap cleanup EXIT

truncate -s 1G "$img"
nix develop -c mkfs.btrfs -q "$img"
sudo mount -o "$opts" "$img" "$mnt"
sudo chown "$(id -u):$(id -g)" "$mnt"
grep " $mnt " /proc/mounts

env GOGO_TEST_BTRFS_DIR="$mnt" GOGO_TEST_BTRFS_REQUIRED=1 "${extra[@]}" \
  nix develop -c cargo nextest run -p gogo-core --test snapshot_btrfs --no-fail-fast
# A build of a small game into the mount: its dir a subvolume, its initial
# snapshot beside it (#403).
env GOGO_TEST_BTRFS_DIR="$mnt" GOGO_TEST_BTRFS_REQUIRED=1 "${extra[@]}" \
  nix develop -c cargo nextest run -p gogo-core --test linuxapp_pipeline --no-fail-fast \
  -E 'test(/^btrfs_/)'
# Reflinks on the mount (design 18 §6).
env GOGO_TEST_BTRFS_DIR="$mnt" GOGO_TEST_BTRFS_REQUIRED=1 \
  nix develop -c cargo nextest run -p gogo-core --test materialize --no-fail-fast \
  -E 'test(=ficlone_reflinks_every_file_where_supported)'
# The e2e helper's subvolume ioctls. Stdlib only; the runner's Python, as in
# the helper tests' job.
env GOGO_TEST_BTRFS_DIR="$mnt" GOGO_TEST_BTRFS_REQUIRED=1 \
  python3 -I scripts/tests/linux-e2e-helper-test.py Subvol
