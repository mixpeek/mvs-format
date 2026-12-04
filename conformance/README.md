# Conformance corpus

The namespaces every MVS reader must read the same way, and the namespaces every reader must refuse.
`build.py` rebuilds `valid/`, `invalid/` and `cases.json` from the two sources below.

| source | what it is |
|---|---|
| `shard/` | Five commit objects that Mixpeek's MVS shard encoded itself (`v2::write::frame::encode`, through `shard/minipeek_check.rs`). `commit-N.json` lists the ops the shard put in commit N. Together they cover upserts with dense, sparse and multi-vector values, a patch, a delete, a delete by filter, a namespace delete, and a body over 64 KiB stored as zstd. |
| `minipeek/` | Namespaces that [minipeek](https://github.com/mixpeek/minipeek) wrote. They hold documents with lineage, bucket objects, unchanged rewrites, a changed row, a removed vector, deleted rows and a deleted collection. |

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

## Results (2026-12-03)

| reader | valid (3) | invalid refused (8) |
|---|---|---|
| `python/` (`mvs`) | 3, every document as expected | 8, each with its code |
| `reader/` (`mvs v2-fsck --strict`) | 3, 0 failures | 6. It accepts **key-mismatch**, which spec A.3.3.1 step 10 requires refusing, and **op-kind**, a check (step 8) its spec section says it skips |
| the MVS shard's decoder (`v2::write::frame::decode`, one object at a time) | every commit | all 6 single-object cases. It never sees the namespace-level cases (gap, key-mismatch) |
