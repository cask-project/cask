#!/usr/bin/env bash
# Runs a command in a VM through the guest init, on a bundle's rootfs, and checks that the bundle
# is unchanged afterwards. The bundle is the V1-8 example bundle (its config.json), with the
# rootfs taken from ROOTFS_DIR. The container root is a copy-on-write clone of the bundle's
# rootfs, so writes in the container never reach the bundle. macOS only: it needs
# Hypervisor.framework, and libkrun and libkrunfw from Homebrew (brew install libkrun libkrunfw).
#
# Usage: scripts/run-guest.sh ROOTFS_DIR [COMMAND [ARG...]]
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
rootfs=${1:?usage: scripts/run-guest.sh ROOTFS_DIR [COMMAND [ARG...]]}
shift
if [[ $# -eq 0 ]]; then
    set -- /bin/sh -c 'cat /etc/alpine-release; echo guest-wrote > /cask-guest-write; cat /cask-guest-write'
fi

init=$(bash "$here/scripts/build-guest-init.sh" | tail -1)

# Unix socket paths are limited to about 104 bytes on macOS, so keep the work directory short.
work="$HOME/.cask-guest-run"
rm -rf "$work"
mkdir -p "$work"

bundle="$work/bundle"
cp -R "$here/crates/cask-runtime/tests/fixtures/example-bundle" "$bundle"
rm -f "$bundle/rootfs/.gitkeep"
cp -c -R "$rootfs/." "$bundle/rootfs/"
install -m 0755 "$init" "$bundle/rootfs/usr/local/bin/cask-guest-init"

clang -o "$work/run-guest" "$here/guest/harness/run-guest.c" \
    -I/opt/homebrew/include -L/opt/homebrew/lib -lkrun -lpthread
codesign --force --sign - --entitlements "$here/spikes/libkrun/hv.entitlements" "$work/run-guest"
# libkrun finds libkrunfw (the guest kernel) only in the working directory.
cp /opt/homebrew/lib/libkrunfw.5.dylib "$work/"

cd "$work"
status=0
./run-guest "$bundle/rootfs" "$work/scratch" "$work/krun.sock" "$@" || status=$?

# The write the container made must not be in the bundle.
if [[ -e "$bundle/rootfs/cask-guest-write" ]]; then
    echo "error: a write in the container reached the bundle" >&2
    status=1
fi
rm -rf "$work/scratch"
exit "$status"
