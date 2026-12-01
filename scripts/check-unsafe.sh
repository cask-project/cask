#!/usr/bin/env bash
# Enforces whitepaper section 8: unsafe code is allowed only in
# cask-runtime and cask-snapshot. Every other crate must forbid it,
# and must not contain the `unsafe` keyword at all.
set -euo pipefail

allowed=("crates/cask-runtime" "crates/cask-snapshot")
fail=0

for dir in crates/*/; do
  dir="${dir%/}"
  skip=0
  for a in "${allowed[@]}"; do [[ "$dir" == "$a" ]] && skip=1; done
  [[ $skip -eq 1 ]] && continue

  root=""
  [[ -f "$dir/src/lib.rs" ]] && root="$dir/src/lib.rs"
  [[ -f "$dir/src/main.rs" ]] && root="${root:-$dir/src/main.rs}"
  if [[ -z "$root" ]] || ! grep -q '^#!\[forbid(unsafe_code)\]' "$root"; then
    echo "error: $dir must declare #![forbid(unsafe_code)] in its crate root"
    fail=1
  fi

  if grep -rn --include='*.rs' -E '\bunsafe\b' "$dir/src"; then
    echo "error: unsafe code found in $dir (only cask-runtime and cask-snapshot may contain it)"
    fail=1
  fi
done

if [[ $fail -ne 0 ]]; then exit 1; fi
echo "unsafe-code check passed"
