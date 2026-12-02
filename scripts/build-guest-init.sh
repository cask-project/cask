#!/usr/bin/env bash
# Builds the guest init (guest/init) for aarch64 Linux, twice, and fails if the two builds differ.
# The build uses only the pinned toolchain and the repo's sources, with paths remapped, so the
# same inputs give the same bytes. The binary is written to target/guest-init/.
set -euo pipefail

here=$(cd "$(dirname "$0")/.." && pwd)
target=aarch64-unknown-linux-gnu
rustup target add "$target" >/dev/null
host=$(rustc -vV | sed -n 's/^host: //p')
lld="$(rustc --print sysroot)/lib/rustlib/$host/bin/rust-lld"

build() {
    local dir=$1
    (
        cd "$here/guest/init"
        RUSTFLAGS="--remap-path-prefix=$here=/src -C relocation-model=static -C strip=symbols -C linker-flavor=ld.lld -C linker=$lld -C link-arg=-static" \
            CARGO_TARGET_DIR="$dir" cargo build --release --locked --target "$target" >&2
    )
    printf '%s\n' "$dir/$target/release/cask-guest-init"
}

first="$here/target/guest-init"
second=$(mktemp -d)
trap 'rm -rf "$second"' EXIT

bin_a=$(build "$first")
bin_b=$(build "$second")

digest() {
    if command -v sha256sum >/dev/null; then
        sha256sum "$1" | cut -d' ' -f1
    else
        shasum -a 256 "$1" | cut -d' ' -f1
    fi
}

sum_a=$(digest "$bin_a")
sum_b=$(digest "$bin_b")
if [[ "$sum_a" != "$sum_b" ]]; then
    echo "guest init is not reproducible: $sum_a != $sum_b" >&2
    exit 1
fi
echo "guest init is reproducible: sha256 $sum_a"
echo "$bin_a"
