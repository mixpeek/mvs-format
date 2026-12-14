# MVS and Lance

[Lance](https://github.com/lance-format/lance) is the closest neighbour: a columnar file and table format built for
ML and multimodal data, with vector indexes, versioned datasets and random access, read through Arrow.

**What they share.** Both keep data in object storage as the only durable copy, both version a dataset so a reader
sees one consistent snapshot, both carry a vector index inside the format, and both hand data to engines as Arrow.

**Where they differ.**

| | MVS | Lance |
|---|---|---|
| Unit | a namespace: every collection of one Mixpeek namespace under one prefix | a dataset: one table |
| How a write lands | a create-only WAL commit object, numbered densely; a compactor folds commits into a generation | a new data file and a new manifest version |
| Vector index | RaBitQ codes plus f16 rerank rows in the generation, the search path Mixpeek's API serves | several (IVF-PQ, IVF-HNSW and others), chosen by the writer |
| Documents | msgpack payloads with any nesting, mapped to Arrow tables per [`spec/sql-tables.md`](../../spec/sql-tables.md) | Arrow columns with Lance encodings |
| Analytics scans | row runs: fine for documents, slower than columnar for wide scans | columnar, built for fast scans and random access |
| Writers | Mixpeek and minipeek | Lance's Python, Rust and Java libraries, and the engines that embed them |
| Integrity checks | every object carries a digest; the WAL a running setsum; two independent readers must agree on a shared corpus | file versions with a documented minimum reader version |

**When to use which.** Use Lance to build and version ML datasets with many tools. Use MVS to read what Mixpeek stores,
exactly as its API serves it, without an export. Copying a namespace into Lance is an Arrow hand-off:
`lance.write_dataset(mvs.tables(ns)["notes"], "notes.lance")`.

**What MVS took from Lance:** an integrations page that says, per engine, how it is called and what checks it
([`docs/integrations.md`](../integrations.md)). Planned: compatibility runs of old writers' files against new readers.

## Upstream log

| date | Lance change or practice | decision |
|---|---|---|
| 2026-12-14 | IVF indexes persisted on disk, quantized, trading recall for RAM | already MVS's design (1-bit RaBitQ codes, float16 rerank rows, on object storage) |
| 2026-12-14 | RaBitQ with 1 to 9 bits per dimension | **measuring**: multi-bit codes against 1-bit plus SQ4, on DBpedia OpenAI 1M and GloVe-100 |
| 2026-12-14 | indexes tracked per table version, with the fragments each covers | already MVS's model; **take** the coverage count (rows searched exactly beside rows searched by index), proposed to the MVS owners |
| 2026-12-14 | an index a reader does not understand is skipped and its fragments scanned | **decline** for serving (a silent full scan turns a version mismatch into an outage; MVS refuses with a named error); offline readers already scan without the index |
| 2026-12-14 | full-zip structural encoding: one fixed-size vector read with no read amplification | MVS rerank rows are already fixed-stride; **take** Lance as an output format for exported vector tables (100 random vectors of 50,000 x 1536: 13 ms from Lance, 1.7 to 1.9 s from Parquet) |
| 2026-12-14 | field ids that survive a rename | **decline**: Mixpeek addresses fields by path and has no rename; WAL ops become named maps at format 2.0 (`format-v2.md` A.3.3.2) |
| 2026-12-14 | adding a column without rewriting data files | **measuring**: what a re-embed rewrites in MVS v2 |
| 2026-12-14 | LanceDB at 10 billion rows: 10 segments, 20 probes, top 100, p50 18 ms, p99 21 ms on random vectors from SSD cache, no recall published | **yardstick**: MVS's scale proof reports the same shape, plus recall@10 and build time per billion rows, on real embeddings |
