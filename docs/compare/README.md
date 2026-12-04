# MVS compared with other open formats

MVS is the format Mixpeek's vector store writes: one namespace of documents, their vectors and their search indexes,
kept as create-only objects under one prefix in object storage. These pages say what each neighbouring format is for,
where MVS differs, and when to use which. They describe the formats as of December 2026; each links its own spec.

| | MVS | [Lance](lance.md) | [Parquet](parquet.md) | [Iceberg](iceberg.md) | [Vortex](vortex.md) |
|---|---|---|---|---|---|
| What it is | a namespace layout: log, snapshots and indexes | a columnar file and table format | a columnar file | a table format over data files | a columnar file |
| Unit you point a reader at | a prefix (`ns/<id>/`) | a dataset directory | a file | a table, through a catalog | a file |
| Transactions and snapshots | yes: numbered WAL commits and generations | yes: versioned manifests | no (one file) | yes: snapshots and a catalog commit | no (one file) |
| Vector index in the format | yes: RaBitQ codes with f16 rerank rows | yes: IVF-PQ, HNSW and others | no | no | no |
| Text (BM25) index in the format | yes | yes (full-text index) | no | no | no |
| Documents with nested fields | yes: msgpack payloads, mapped to Arrow | yes: Arrow types | yes: nested types | yes, through its data files | yes: Arrow types |
| Columnar compression for analytics | no: payloads are pages of rows | yes | yes | yes, through Parquet or ORC | yes, its focus |
| Who writes it | Mixpeek and minipeek | many tools | almost everything | many engines | Vortex libraries |

**Use MVS** when the data is a Mixpeek namespace and you want to read it in place, with the exact documents and
vectors the API serves, from DuckDB, pandas, Polars, Spark or LangChain, without an export.

**Use another format** for general analytics tables (Parquet, or Iceberg when you need a table with history),
for ML datasets you write yourself with many tools (Lance), or for compressed columnar scans (Vortex). Exporting a
namespace to Parquet is one `COPY` from DuckDB ([`lifecycle/`](../../lifecycle/)).
