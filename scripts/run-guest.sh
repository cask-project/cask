#!/usr/bin/env bash
# Boots a guest with libkrun and checks that the guest init runs a command and reports its exit
# status over vsock. macOS only: it needs Hypervisor.framework and libkrun and libkrunfw from
# Homebrew (brew install libkrun libkrunfw).
#
# Usage: scripts/run-guest.sh ROOTFS_DIR [COMMAND [ARG...]]
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
rootfs=${1:?usage: scripts/run-guest.sh ROOTFS_DIR [COMMAND [ARG...]]}
shift
if [[ $# -eq 0 ]]; then
    set -- /bin/echo hello-from-guest
fi

init=$(bash "$here/scripts/build-guest-init.sh" | tail -1)
install -m 0755 "$init" "$rootfs/usr/local/bin/cask-guest-init"

# Unix socket paths are limited to about 104 bytes on macOS, so keep the work directory short.
work="$HOME/.cask-guest-run"
rm -rf "$work"
mkdir -p "$work"
clang -o "$work/run-guest" "$here/guest/harness/run-guest.c" \
    -I/opt/homebrew/include -L/opt/homebrew/lib -lkrun -lpthread
codesign --force --sign - --entitlements "$here/spikes/libkrun/hv.entitlements" "$work/run-guest"
# libkrun finds libkrunfw (the guest kernel) only in the working directory.
cp /opt/homebrew/lib/libkrunfw.5.dylib "$work/"

cd "$work"
./run-guest "$(cd "$rootfs" && pwd)" "$work/krun.sock" "$@"
