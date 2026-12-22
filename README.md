# MVS storage format

The open specification of MVS, the vector store inside [Mixpeek](https://mixpeek.com).

MVS keeps every namespace as plain objects in your own bucket: a write-ahead log, immutable generations,
payload runs, vector indexes, filter postings and BM25 files. This repository documents those objects
byte for byte, so any engine can read your data where it already is, with no export and no second copy.

Status: **draft.** The format is what MVS writes in production today (2.0-draft). It becomes 2.0 when
the changes listed in [`spec/format-v2.md`](spec/format-v2.md) Part D land and three independent readers
pass the conformance corpus.

## What's here

| path | what |
|---|---|
| [`spec/format-v2.md`](spec/format-v2.md) | the storage format: keys, commit objects and protocol, segments, indexes, postings, search |
| [`spec/format-v1.md`](spec/format-v1.md) | the v1 snapshot format, which namespaces used before v2 (cited as MSF-SPEC in the reader) |
| [`spec/sql-tables.md`](spec/sql-tables.md) | how a collection reads as a SQL table in place: rows, columns, types, one commit per query |
| [`docs/sql/`](docs/sql/README.md) | querying a namespace in place from PostgreSQL (and managed Postgres through `postgres_fdw`), DuckDB, Trino and ClickHouse, with vector search in SQL; each engine checked by `sql/e2e.py` |
| [`reader/`](reader/) | `msf-read`, a standalone reader and validator in Rust that links none of the MVS shard: `mvs fsck` for v1, `mvs v2-fsck` for v2 |
| [`lifecycle/`](lifecycle/) | the end-to-end checks: a namespace read live through DuckDB, Polars and pandas, exported to Parquet, and compared value by value with the Mixpeek or minipeek API that serves it; and Looker's path, the generated LookML queried through the Postgres-wire endpoint by psycopg and pgjdbc. Results on production namespaces |
| [`python/`](python/) | `mvs`, a pure-Python reader, writer and search with DuckDB, Polars, pandas, DataFusion, Ray, Daft, Hugging Face datasets, Spark, PyTorch, PyArrow, LangChain and Looker connectors. The list, with what checks each, is [`docs/integrations.md`](docs/integrations.md) |
| [`conformance/`](conformance/) | namespaces the MVS shard and minipeek wrote, plus broken ones every reader must refuse, with each reader's results |
| [`docs/architecture.md`](docs/architecture.md) | what MVS is built on: each open project under it, what it is used for, whether that use is shipped, and the measured numbers with their conditions |
| [`docs/compare/`](docs/compare/README.md) | MVS next to Lance, Parquet, Iceberg and Vortex: what each is for, and when to use which |
| [`llms.txt`](llms.txt) | the repository in one page for language models and agents |

## Roadmap

| piece | state |
|---|---|
| Storage format spec, 2.0-draft | here |
| SQL table mapping | here, 0.1 draft |
| Reader and validator (`reader/`): v1 in full, v2 commit chain and WAL integrity | here |
| Python reader and writer (`python/`): the WAL, documents at any commit, Arrow tables per the SQL mapping, exact vector search | here |
| Connectors (`python/`): DuckDB, Polars, pandas, DataFusion, Ray, Daft, Hugging Face datasets, Spark, PyTorch, PyArrow datasets; local or s3://, gs://, az:// | here, for every v2 namespace, compacted or not |
| LangChain (`python/mvs_format/langchain.py`): a VectorStore and retriever over a namespace | here: passes LangChain's own conformance suite (`langchain-tests`) |
| Looker (`python/mvs_format/looker.py`): LookML generated per collection, and a read-only Postgres-wire endpoint Looker's PostgreSQL 9.5+ dialect connects to | here: every field of 7 production Mixpeek namespaces and minipeek's answers through psycopg and pgjdbc as Python computes it; runs in CI |
| Independent generation reader in pure Python (`python/mvs_format/generation.py`): meta.json, payload runs, id runs, cluster objects' rerank rows | here |
| Multi-vector fields (`python/mvs_format/multivec.py`): the `MVS_MVF1` object written and read, and MaxSim with the shard's scores bit for bit | here: checked against an object and scores the shard's own code wrote (`conformance/mvf1/`) |
| Multi-vector in Rust (`index/`): the `MVS_MVF1` codec, MaxSim and `build --multi`; MUVERA candidates (spec B.10.7) in Rust and Python | here: Rust matches `conformance/mvf1/` byte for byte and score for score; MUVERA's two implementations match bit for bit. No generation writer emits a MUVERA stage yet |
| Conformance corpus: namespaces from the shard and minipeek, eight broken ones every reader must refuse | here |
| End-to-end check (`lifecycle/`): Mixpeek and minipeek namespaces read live through DuckDB, Polars and pandas and exported to Parquet, equal to the API value by value | here: 7 production Mixpeek namespaces and minipeek's example, every stored value and vector equal; minipeek's leg runs in CI |
| v2 generations to Arrow in the Rust library, with search over the index (RaBitQ codes, postings) | in progress |
| SQL engines (`docs/sql/`, `sql/`): PostgreSQL through the `mvs-postgres` image (PL/Python and pgvector, no copy), and through it `postgres_fdw`, Trino, ClickHouse, MariaDB, Spark and DuckDB | here: `sql/e2e.py` in CI, every engine equal to the Python reader |
| DuckDB extension with vector search | planned |
| The 2.0 changes (Part D) and the evolution rules (Part C) | planned |

## Validate a namespace

```bash
cd reader && cargo build --release
./target/release/mvs --root <store root, the directory holding ns/> --namespace <ns> v2-fsck
```

A namespace that has only `exists.json` and its WAL, with no generation yet, is valid
(`spec/format-v2.md` A.4.5).

## Documentation

How Mixpeek stores your vectors and documents in your bucket:
https://mixpeek.com/docs/vector-store/storage-format

[minipeek](https://github.com/mixpeek/minipeek) is Mixpeek on your laptop: the same API and manifests, in
one process.

## Contributing

Issues and pull requests are welcome. Sign off each commit (`git commit -s`) to certify the
[Developer Certificate of Origin](https://developercertificate.org/); there is no CLA.

## License

Apache-2.0. See [LICENSE](LICENSE).
