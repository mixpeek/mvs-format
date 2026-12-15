# mvs-index

Writes and searches the index objects of an MVS v2 generation (spec part B) on a local directory or any
S3-compatible store, with no server. It is the code the MVS shard uses for these objects, moved here so this
repository is where the format's index lives.

```bash
cargo build --release
B=target/release/mvs-index

# rows: a .npy of float32 vectors and a JSONL of payloads in the same order, each with its id under "id"
$B build  --uri ./plane --ns ns_demo --vectors v.npy --payloads p.jsonl --keyword label --numeric price
$B append --uri ./plane --ns ns_demo --vectors more.npy --payloads more.jsonl --batch 100
$B search --uri ./plane --ns ns_demo --queries q.npy --k 10 \
          --filter '{"op":"eq","field":"label","value":"sale"}' --hydrate
$B search --uri s3://bucket/prefix --ns ns_demo --queries q.npy --pin   # AWS_ENDPOINT_URL for S3-compatible stores
```

`search` prints one JSON object per query: the hits, and what the query read (`waves` of concurrent requests,
`gets`, `lists`, `bytes`).

## A build in three steps

`build --local` (the MVS compactor's layout) is `plan`, then `encode` per partition, then `finish`. The steps are
commands too, so the middle one can run in other processes or on other machines:

```bash
$B plan   --vectors v.npy --out plan.json                      # which rows go to which partition
$B encode --vectors part.npy --ids part-ids.jsonl --parts parts.json --stage ./stage
$B finish --uri ./plane --ns ns_demo --payloads p.jsonl --stage ./stage --dim 1536 --writer-uid 7
```

`encode` takes some partitions' rows back to back (`parts.json` is `[{"pid", "start", "len"}]`) and writes each
partition's object and a small meta file into the stage directory; `finish` checks each object against its meta,
that every partition and every row is there, and commits. A partition's object depends only on its number, its ids
and its vectors, so with one `--writer-uid` the result is byte for byte what `build --local --writer-uid` writes
(`tests/split_build.rs`).

Measured on 999,000 rows of 1536 dimensions, 8 cores a node (2026-12-15): one process 87 s; the encode step spread
over two nodes 129 s, because encode is about 23 s of the build and planning, moving the rows and finishing stay on
one machine. What does spread well is one build per namespace or shard: 8 shards of 125,000 rows took 97 s one
after another and 49 s as tasks across two nodes, each shard's files identical either way.

## What a build writes

| Object | Spec | Notes |
|---|---|---|
| cluster objects (`MVS_RRC2`) | B.3 | sub-clusters of about 400 rows: RaBitQ codes, ids, SQ4 rows, f16 rerank rows |
| head (`MVS_RRH1` v4) | B.2 | every sub-cluster's centroid and place |
| payload and id runs (`MVS_PST2`, `MVS_IDX1`) | B.6 | |
| keyword postings (`MVS_RRD1`, `MVS_RRK1`) | B.7.2, B.7.3 | plus code copies of the values holding at most 1/8 of the rows |
| numeric postings (`MVS_RRN1`) | B.7.4 | plus a footer copy and a code column in value order |
| `meta.json`, chain entry | A.3.1, A.3.4 | the chain entry is written last: the commit point |

Sub-clusters come from k-means over every row (`--local` clusters within each partition instead, as the MVS
compactor does). `--codes rabitq1pr` writes residual codes; `rabitq1` sign codes are the default.

The code copies, the footer copy and the code column are optional: a reader that does not know them answers through
the row sets and the footer, one wave later. See [`../bench/`](../bench/) for what they buy.

## How a search reads

Pinned to a version (`--pin`), every query is three waves of concurrent ranged GETs: `meta.json` with the head, the
filter's directory and the WAL commits above the generation; then the codes of the probed clusters or the filter's
code copy; then the f16 rerank rows of the best candidates. Unpinned, a LIST of the chain and the WAL and a GET of
the newest chain entry come first. Rows in the WAL tail are scored exactly and replace the generation's.

## Tests

`cargo test` runs the kernels' tests and an end-to-end check against brute force. `tests/cross_read.py` has the
pure-Python reader read back everything the binary wrote.
