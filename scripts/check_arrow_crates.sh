#!/usr/bin/env bash
# Every Rust Arrow dependency is the official arrow-rs family, never arrow2 or a fork (Polars and Daft both had to
# leave arrow2 once it went unmaintained). Fails when any Cargo.lock in the repository names a banned crate.
set -euo pipefail
banned='^name = "(arrow2|polars-arrow|arrow-format)"$'
found=0
while IFS= read -r lock; do
  if grep -Eq "$banned" "$lock"; then
    echo "banned Arrow crate in $lock:"; grep -En "$banned" "$lock"; found=1
  fi
done < <(git ls-files '*Cargo.lock')
exit $found
