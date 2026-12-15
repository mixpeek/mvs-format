# What MVS is built on

MVS is the vector store inside [Mixpeek](https://mixpeek.com). It keeps every namespace as plain objects in a
bucket, and it is built on open projects wherever one already does the job well. This page lists each of them, what
MVS uses it for, and how far along that use is.

Each row carries one of three states:

- **shipped**: runs in Mixpeek's production today.
- **in rollout**: merged and deployed, and not yet on for every request or namespace.
- **measured prototype**: built and measured, with the numbers below, and not part of the product yet.

Last checked against the code on 2026-12-15.

## The stack

| layer | built on | what MVS uses it for | state |
|---|---|---|---|
| Object storage | [Apache OpenDAL](https://opendal.apache.org) 0.59 | every read and write to Google Cloud Storage, Amazon S3 and S3-compatible stores, and the local filesystem | shipped |
| Runtime | Rust on [Tokio](https://tokio.rs) | the serving and compaction processes | shipped |
| RPC | [tonic](https://github.com/hyperium/tonic) 0.12 and [prost](https://github.com/tokio-rs/prost) 0.13 (gRPC, Protocol Buffers) | the interface between the API and the store | shipped |
| Keyword search | [Tantivy](https://github.com/quickwit-oss/tantivy) 0.22 | BM25 over text fields, one index per field, stored file by file in the bucket | shipped |
| Stemming and stop words | Tantivy's Snowball English stemmer and a fixed 127-word stop list | the `english` analyzer on a text field ([spec B.8](../spec/format-v2.md)) | shipped 2026-12-15 |
| Grouped aggregates | [Apache DataFusion](https://datafusion.apache.org) 45 over [Apache Arrow](https://arrow.apache.org) batches | `GROUP BY` with count, sum, avg, min, max and count distinct, run next to the data | in rollout: deployed, off by default |
| Interchange | Apache Arrow | the Python reader hands a namespace to DuckDB, Polars, pandas, DataFusion, Spark, Ray and Daft as Arrow tables | shipped |
| SQL engines | PostgreSQL, DuckDB, Trino, ClickHouse and others ([`docs/sql/`](sql/README.md)) | querying a namespace where it is, with no copy | shipped |
| Large builds and re-embeds | [Ray](https://www.ray.io) scheduling the Rust index kernel in this repository ([`index/`](../index/)) | building many shards' indexes in parallel | measured prototype |
| Compression and math | [zstd](https://github.com/facebook/zstd), [rayon](https://github.com/rayon-rs/rayon), [ndarray](https://github.com/rust-ndarray/ndarray), [half](https://github.com/starkat99/half-rs) (float16), [xxHash](https://xxhash.com) (XXH3) | payload compression, parallel encoding, vector math, half-precision rerank rows, a digest on every block | shipped |
| Format | this repository, Apache-2.0 | the spec, a conformance corpus, and readers in Rust and Python | shipped as 2.0-draft |

## What MVS keeps as its own

These are the parts where the design is the product, so MVS implements them itself. Each one is written down in
[`spec/format-v2.md`](../spec/format-v2.md), byte for byte.

- **The write log.** A write is one create-only object in the namespace's log, and a search reads the log's
  unindexed tail exactly, so a new document is searchable before any index is rebuilt.
- **The vector index.** Inverted lists with 1-bit RaBitQ codes for the first pass and float16 rows for the rerank,
  laid out so a query needs few dependent rounds of object reads.
- **The cold read path.** How a query on a namespace nobody has touched reads the fewest objects, and which blocks
  are cached on memory and local disk afterwards.
- **Generations and compaction.** Immutable generations chained by create-only entries, with a running checksum of
  the log each one covers, so a reader can prove a generation is the log replayed.
- **Tenancy and tiering.** One prefix per namespace, access rules applied on every read, and idle data moved to
  cheaper storage.

## Numbers, with their conditions

**A cold vector query: 328 ms at the median, 425 ms at the 99th percentile.** One million 1536-dimension vectors
(DBpedia entities embedded with an OpenAI model) in a Google Cloud Storage bucket, queried from a machine in the
bucket's region with the block cache off and connections open, 200 queries. Each query made 106 requests in 4
dependent rounds and read 9.3 MB.

**English stemming and stop words: nDCG@10 up 3.8% to 9.1%, with an index 25% to 37% smaller.** Five BEIR test sets
(SciFact, NFCorpus, ArguAna, SCIDOCS, FiQA), 3,633 to 57,638 documents each, top 10, the default analyzer against
`english`, through the store's own index build and search code on an in-memory object store. SciFact went from
0.648 to 0.680 and FiQA from 0.233 to 0.246. Median query time was within 4% or lower on every set. In production, a
field declared `english` returns the documents holding "runs" and "running" for the query "run".

**Grouped aggregates next to the data: 5.0 to 5.4 s where the row-by-row path took 28 to 37 s.** One million
documents on an S3-compatible store, three `GROUP BY` requests with count, sum, avg, max and count distinct. The
answers were equal row for row.

**A re-embed that writes only the new field: 1.7 GB written where it was 10.2 GB, in 27 s where it was 142 s.**
200,000 rows holding a 1536-dimension field and a payload, then a 384-dimension field written to every row in 100
batches, on an in-memory object store with production compaction settings. The existing field's objects went from
8.5 GB rewritten to 24 MB. State: in rollout. The store does this for a write that carries vectors alone; Mixpeek's
public write API does not send such a write yet. In production, 20,000 rows given a second vector field this way had
no object of their first field rewritten.

**Ray running the index kernel: 2.0 times faster on two nodes.** Eight shards of 125,000 rows each, a full index
rebuild per shard: 97.4 s on one node, 48.6 s on two. Every output file was byte-identical to the single-node build.
One large shard split across nodes was slower than one process (129 s against 87 s), so the prototype runs one
shard per task.

## Why this matters for scale

- Storage scales with the bucket. MVS holds no data on a serving machine that it cannot read back from objects.
- Serving machines are stateless over that bucket, so adding one adds read capacity, and losing one loses no data.
- Index builds are a pure function of a namespace's objects, which is what lets a scheduler such as Ray run them in
  parallel and get identical bytes.
- When Tantivy, DataFusion, Arrow or OpenDAL improve, MVS takes the improvement with a version bump.

## Next

- Read the format: [`spec/format-v2.md`](../spec/format-v2.md).
- Query a namespace from your own engine: [`docs/sql/`](sql/README.md) and [`python/`](../python/README.md).
- Talk to an engineer about your workload: https://mixpeek.com/demo
