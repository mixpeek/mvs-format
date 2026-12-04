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
