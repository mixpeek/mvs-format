# Conformance corpus

The namespaces every MVS reader must read the same way, and the namespaces every reader must refuse.
`build.py` rebuilds `valid/`, `invalid/` and `cases.json` from the two sources below.

| source | what it is |
|---|---|
| `shard/` | Five commit objects that Mixpeek's MVS shard encoded itself (`v2::write::frame::encode`, through `shard/minipeek_check.rs`). `commit-N.json` lists the ops the shard put in commit N. Together they cover upserts with dense, sparse and multi-vector values, a patch, a delete, a delete by filter, a namespace delete, and a body over 64 KiB stored as zstd. |
| `minipeek/` | Namespaces that [minipeek](https://github.com/mixpeek/minipeek) wrote. They hold documents with lineage, bucket objects, unchanged rewrites, a changed row, a removed vector, deleted rows and a deleted collection. |
| `mvf1/` | One multi-vector field's `MVS_MVF1` object (spec B.10) and the record `meta.json` keeps for it, written by the shard's own encoder, with MaxSim scores from the shard's own scorer. `gen.sh` rebuilds it from the shard's source at the commit in `SHARD_COMMIT`. It is an object, not a namespace: `build.py` leaves it as it is, and `python/tests/test_multivec.py` checks it. |
| `compacted/` | The same minipeek namespaces after the MVS shard's own compactor folded them into a generation (chain/, gen/, blobs/; `Compactor::run_once` until idle, in shard-rs test `minipeek_compact.rs`). The shard's fsck is clean on both, and msf-read reports 0 failures. This is minipeek output turned into Mixpeek-native data with nothing translated. Beside them, `ns_6d76663173`: multi-vector fields of 128 and 64 dimensions that the shard both wrote and compacted (shard-rs test `mvs_format`, ref-check 51119814342), with a patch, an upsert of the other field with an empty payload on a row holding both, and a delete, over two generations. Its tokens read from `MVS_MVF1` equal the logged f32 values bit for bit. |

- **`valid/shard-compacted-*`** have `"generation": true`: their documents are what folding the full log gives, and a
  generation reader must read the same from the generation. Until one exists, `python/` refuses them with
  UnknownTag, and both readers must still agree on the log's running setsum. (`python/` now reads them through the
  generation.)
- **`valid/<case>/`** is a plane root (`ns/<id>/...`). Its `expected.json` gives, after each commit, the number of
  live documents and the sha256 of their sorted ids, then the final documents in full: id, payload, and each
  vector's kind, shape and sum.
- **`invalid/<case>/`** holds a namespace `bad` that a reader must refuse with the code `cases.json` names. Each case
  is one change away from `valid/shard-ops`.

| invalid case | code | the change |
|---|---|---|
| digest | DigestMismatch | one body byte |
| magic | DigestMismatch | the leading magic |
| version | UnknownTag | commit object version 2, digest recomputed |
| frame-crc | DigestMismatch | a frame's CRC-32, digest recomputed |
| op-kind | UnknownTag | op kind 9, CRC and digest recomputed |
| gap | BlockMissing | commit 2 deleted below commit 3 |
| key-mismatch | DigestMismatch | commits 1 and 2 swapped between their keys |
| trailing-bytes | DigestMismatch | two bytes after the last frame |

## Results (2026-12-22)

| reader | valid (6) | invalid refused (8) |
|---|---|---|
| `python/` (`mvs`) | 6, every document as expected. It reads the 3 compacted ones through their generations: dense vectors at f16 precision, multi-vector tokens bit for bit | 8, each with its code |
| `reader/` (`mvs v2-fsck --strict`) | 6, 0 failures, including I19 over the shard's chain entries | all 8 |
| the MVS shard's decoder (`v2::write::frame::decode`, one object at a time) | every commit | all 6 single-object cases. It never sees the namespace-level cases (gap, key-mismatch) |
