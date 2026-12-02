#!/usr/bin/env bash
# Fails unless the guest kernel recorded in guest/kernel.lock is at least the minimum (5.11, the
# kernel floor of V0-5). GUEST_KERNEL_LOCK overrides the lock file, for testing the check.
set -euo pipefail

lock=${GUEST_KERNEL_LOCK:-$(cd "$(dirname "$0")/.." && pwd)/guest/kernel.lock}
value() { sed -n "s/^$1=//p" "$lock"; }
kernel=$(value kernel)
minimum=$(value minimum)
if [[ -z "$kernel" || -z "$minimum" ]]; then
    echo "error: $lock must set kernel and minimum" >&2
    exit 1
fi
lowest=$(printf '%s\n%s\n' "$minimum" "$kernel" | sort -V | head -n1)
if [[ "$lowest" != "$minimum" ]]; then
    echo "error: guest kernel $kernel is older than the minimum $minimum" >&2
    exit 1
fi
echo "guest kernel $kernel is at least $minimum"
