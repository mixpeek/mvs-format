#!/usr/bin/env bash
# Rebuild conformance/mvf1/ from the MVS shard's own source (the monorepo is not public; a Mixpeek reviewer runs this).
#
#   conformance/mvf1/gen.sh /path/to/mixpeek [commit]
#
# Takes server/mvs/shard-rs/src/v2/segment/multi.rs whole, and the functions it calls from index/multivec.rs and
# index/simd.rs, unchanged, at the commit (default the one below), builds them with shard_mvf1.rs in a scratch
# crate, and writes field.mvf, multi.json, docs.json and scores.json here. See shard_mvf1.rs for what each holds.
set -euo pipefail
MONO=${1:?the mixpeek monorepo}
SHA=${2:-09443f53cd6}
HERE=$(cd "$(dirname "$0")" && pwd)
WORK=$(mktemp -d)
trap 'rm -rf "${WORK:?}"' EXIT
src() { git -C "$MONO" show "$SHA:server/mvs/shard-rs/src/$1"; }
# Top-level items from a file, named by how their first line starts, each from that line to the first line that is exactly "}".
ITEMS='
import re, sys
text, names = sys.stdin.read().split("\n"), sys.argv[1:]
out = []
for name in names:
    start = next(i for i, l in enumerate(text) if re.match(r"^" + re.escape(name) + r"\b", l))
    end = next(i for i in range(start, len(text)) if text[i] == "}")
    out += text[start:end + 1] + [""]
print("\n".join(out))
'
items() { python3 -c "$ITEMS" "$@"; }
mkdir -p "$WORK/src/index"
cat > "$WORK/Cargo.toml" <<'TOML'
[package]
name = "shard-mvf1"
version = "0.0.0"
edition = "2021"
[[bin]]
name = "shard-mvf1"
path = "src/main.rs"
[dependencies]
anyhow = "1"
bytes = "1"
serde_json = "1"
xxhash-rust = { version = "0.8", features = ["xxh3"] }
TOML
cp "$HERE/shard_mvf1.rs" "$WORK/src/main.rs"
src v2/segment/multi.rs > "$WORK/src/multi.rs"
{
  echo "#![allow(dead_code)]"
  echo "use super::simd;"
  src index/multivec.rs | items 'pub struct MultiVec' 'impl MultiVec' 'pub fn row8_bytes' 'pub fn row1_bytes' \
    'pub fn row32_bytes' 'pub fn encode_rows' 'pub(crate) fn maxsim_f32' 'pub(crate) fn maxsim_rows8'
} > "$WORK/src/index/multivec.rs"
{
  echo "#![allow(dead_code)]"
  echo "/// Stand-in: the shard dispatches to dot_product_generic, or the same function compiled with AVX2 on x86_64."
  echo "pub fn dot_product(a: &[f32], b: &[f32]) -> f32 { dot_product_generic(a, b) }"
  src index/simd.rs | items 'fn dot_product_generic' 'pub fn l2_norm' 'pub fn cosine_with_norm'
} > "$WORK/src/index/simd.rs"
cargo run -q --release --manifest-path "$WORK/Cargo.toml" -- "$HERE"
git -C "$MONO" rev-parse "$SHA" > "$HERE/SHARD_COMMIT"
