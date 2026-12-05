# Results

Measured 2026-12-04 and 12-05 with this directory's harness on one Linux machine (16 cores shared with other work;
each run pinned to 4 of them), RustFS 1.0.7 behind the counting proxy. Latency "on" is with the proxy's S3-like link:
20 ms to the first byte and 100 MB/s a connection. Full tables: [`results/small-merged.md`](results/small-merged.md)
(Cohere 100k) and [`results/medium-merged.md`](results/medium-merged.md) (Cohere 1M); raw numbers in the `.json`
beside each.

Every query is a fresh reader with nothing cached. Indexed formats show the cheapest swept setting that reached the
recall target in the sweep; the final run's recall can land a little under it, since the sweep and the final run
use different queries (20 or 30 of them). Scan formats are exact.

MVS appears as `mvs` (a reader that knows only the namespace: it lists the chain and the WAL first) and
`mvs-pinned` (a reader that holds the version, as a client does after opening), each with `rabitq1` 1-bit codes or
`rq4` 4-bit codes (spec B.4.6).

## Cohere 100k (768-d), recall@10 target 0.95

| Query | Format | recall@10 | round trips | GETs | MB read | p50 on |
|---|---|---|---|---|---|---|
| unfiltered | mvs-rq4-pinned | 0.948 | 3 | 41 | 2.8 | 178 ms |
| | mvs-pinned | 0.956 | 3 | 85 | 3.8 | 191 ms |
| | mvs | 0.962 | 5 | 131 | 2.2 | 361 ms |
| | Lance IVF_PQ (m96) | 0.964 | 19.5 | 181 | 3.9 | 834 ms |
| | Lance IVF_HNSW_SQ | 0.948 | 15.5 | 40 | 68.5 | 987 ms |
| | Vortex (scan) | 1.0 | 4.2 | 21 | 272 | 1,060 ms |
| | Parquet (DuckDB scan) | 1.0 | 3.4 | 143 | 284 | 1,208 ms |
| keyword filter, 1% of rows | mvs-rq4-pinned | 0.986 | 3 | 21 | 0.6 | 109 ms |
| | Lance IVF_PQ (m96) | 0.982 | 34 | 375 | 7.9 | 1,721 ms |
| | Vortex (scan) | 1.0 | 6.5 | 25 | 272 | 838 ms |
| id range, 1% of rows | mvs-rq4-pinned | 0.984 | 3 | 18 | 1.0 | 116 ms |
| | Vortex (scan) | 1.0 | 5 | 5 | 3.3 | 169 ms |
| | Parquet (DuckDB scan) | 1.0 | 5 | 5 | 6.1 | 385 ms |

| Format | storage | build | commit of 100 rows | commit round trips | query right after |
|---|---|---|---|---|---|
| MVS (rabitq1) | 235 MB | 15 s | 136 ms, 1 PUT | 4 (2 after 1b899e1) | 166 ms |
| MVS (rq4) | 252 MB | 21 s | 150 ms, 1 PUT | 4 (2 after 1b899e1) | 207 ms |
| Lance IVF_PQ (m96) | 320 MB | 92 s | 275 ms, 3 PUTs | 6 | 958 ms |
| Lance IVF_HNSW_SQ | 404 MB | 85 s | 331 ms, 3 PUTs | 6 | 1,068 ms |
| Vortex | 272 MB | 4 s | 130 ms, 1 PUT | 3 | 1,158 ms |
| Parquet | 284 MB | 18 s | 155 ms, 1 PUT | 1 | 1,609 ms |
| Arrow IPC | 310 MB | 1 s | 129 ms, 1 PUT | 3 | 1,083 ms |
| Iceberg | 293 MB | 14 s | 913 ms, 4 PUTs | 19 | 2,773 ms |

Build times include each adapter's conversion from Parquet; MVS's includes writing its input files.

## Cohere 1M (768-d)

| Query | Format | recall@10 | round trips | GETs | MB read | p50 on |
|---|---|---|---|---|---|---|
| unfiltered | mvs-pinned | 0.933 | 3 | 147 | 9.1 | 370 ms |
| | mvs-rq4-pinned | 0.933 | 3 | 54 | 14.6 | 346 ms |
| | Lance IVF_PQ (m96) | 0.950 | 25.7 | 259 | 11.8 | 1,292 ms |
| | Lance IVF_HNSW_SQ | 0.977 | 15.3 | 76 | 122 | 1,073 ms |
| | Vortex (scan) | 1.0 | 6.6 | 170 | 2,713 | 46,451 ms |
| | Parquet (DuckDB scan) | 1.0 | 3.9 | 1,406 | 2,845 | 10,067 ms |
| keyword filter, 1% of rows | mvs-rq4-pinned | 0.983 | 3 | 28 | 6.3 | 263 ms |
| | Lance IVF_PQ (m96) | 0.880 | 32.7 | 345 | 18.8 | 1,919 ms |
| | Lance IVF_HNSW_SQ | 0.927 | 14.2 | 132 | 236 | 1,923 ms |
| id range, 1% of rows | mvs-rq4-pinned | 0.997 | 3 | 25 | 6.8 | 308 ms |
| | Vortex (scan) | 1.0 | 8 | 9 | 44.8 | 606 ms |
| | Parquet (DuckDB scan) | 1.0 | 3.9 | 8 | 50.5 | 866 ms |

Storage at 1M: MVS 2.36 GB (rabitq1) and 2.53 GB (rq4), Vortex 2.72 GB, Parquet 2.84 GB, Lance IVF_PQ 3.19 GB,
Lance HNSW 4.04 GB. Commit of 100 rows: MVS 86 ms in 2.1 round trips, Lance 196 to 202 ms in 6, Parquet 269 ms in
1, Vortex 807 ms in 3.

The MVS picks at 1M came in under 0.95 on their final queries. Measured directly on 200 queries (`--pin`, same
generation): rabitq1 with a 6.4 MB budget and a pool of 128 reaches 0.954 in 3 round trips, 150 GETs and 9.1 MB;
13.6 MB reaches 0.974 in 200 GETs and 16.5 MB.

## Where MVS leads, and where it does not

On the job MVS is built for (a reader with nothing cached answering a filtered top-k from object storage, on data
that keeps taking writes) MVS is the fastest format measured at both sizes, on every query shape: 3 to 30 times
faster than Lance's indexes, and 1.5 to 130 times faster than the scans. It also reads the fewest bytes, stores the
fewest, and makes new rows visible to the next reader the fastest.

It does not lead on every number:

- **GETs.** The scans read a few very large ranges: Vortex answers an unfiltered query at 100k in 21 GETs of
  272 MB, and Parquet and Vortex answer the 1% id range in 5 to 9 GETs because those rows sit together in id
  order. Lance HNSW uses 40 to 76 GETs to MVS rq4's 41 to 54. MVS can trade bytes for requests per query:
  `--rerank-gap 128` takes the unfiltered 100k query to 20 GETs at 3.9 MB.
- **Build time.** Vortex (4 s), Arrow IPC (1 s) and Parquet build no index. Among indexed formats MVS builds
  fastest at 100k; at 1M the MVS build (258 to 427 s on 4 shared cores) is slower than Lance's (228 to 244 s).
- **Write round trips.** A Parquet commit is one PUT of a new file. An MVS commit is a numbered, create-only WAL
  object, so a writer that knows nothing first lists the WAL: 2 round trips.
- **Recall.** The scans are exact. MVS and Lance trade recall for cost through their search settings.

## Changes made to MVS during this benchmark, each measured before and after

| Change | Before | After |
|---|---|---|
| k-means over every row instead of within each partition | recall@10 0.908 at 0.8 MB | 0.938 at 0.8 MB |
| head read beside `meta.json`, adjacent code sections merged | 6 round trips, 677 GETs (default budget) | 5, 101 |
| keyword code copies (B.7.9) | 1% filter: 974 GETs, or recall 0.84 probing | 0.999 recall in 130 GETs |
| numeric code column and footer copy (B.7.9) | 1% range: recall 0.84 | 0.998 at 0.75 MB |
| broad ranges read the rows they drop | 99% range at 1M: 24.7 MB | 9.3 MB |
| k-means by blocked matrix products | 23.4 CPU-seconds at 100k; 697 s wall at 1M | 7.3; 130 s |
| rq4 codes (B.4.6) | 101 GETs at recall 0.958 | 36 GETs at 0.959 |
| rerank rows 32 apart share a GET | 37 GETs | 28 GETs (+0.3 MB) |
| append lists the chain and the WAL together | 4 round trips a commit | 2 |

Tried and dropped: `rabitq1pr` residual 1-bit codes (lower recall than `rabitq1` at every pool size), and scoring
probes from the unread SQ4 rows (recall 0.64 to 0.79).

## Reproduce

See [`README.md`](README.md). `MVS_INDEX_BIN` names the `mvs-index` binary
(`cargo build --release --manifest-path index/Cargo.toml`).
