# Changelog

User-visible changes to the spec, the readers and the connectors. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow [Semantic Versioning](https://semver.org/).
Spec versions (2.0-draft) are separate from package versions.

## Unreleased

### Fixed

- The fold now matches the shard's (`v2/write/apply.rs`), now stated in spec A.4:
  - An upsert of a stored row merges its payload, `{**old, **new}`. Readers used to replace it.
  - A patch's `unset` removes top-level keys literally.
  - A patch on a non-object payload does nothing.
  - In `mvs-index`, an upsert that leaves out the searched field keeps the row's generation vector; it used to
    drop the row from the results. A filter on tail rows judges the payload merged with the generation's.
  - Found by the shard-compacted fixture `ns_6d76663173`: the shard's generation and the old log replay disagreed
    on row `r01`.

### Added

- `conformance/compacted/ns_6d76663173`: multi-vector fields the MVS shard wrote and compacted itself, in the corpus
  as `valid/shard-compacted-ns_6d76663173`.

- Spec B.10.7: MUVERA candidates over a multi-vector field. The encoding's seed and parameters live in the field's
  `MultiRef`, and every random choice is a bit of seeded xxh3, so implementations agree bit for bit. Settles open
  question 25.
- `mvs_format.muvera` (fixed dimensional encodings) and `search_multi(..., muvera=, candidates=, candidate_ids=)`.
- `mvs-index`: the `MVS_MVF1` codec and MaxSim kernels (`v2::segment::multi`), checked byte for byte and score for
  score against `conformance/mvf1`; `muvera`, checked bit for bit against `conformance/muvera/vectors.json`; and
  `build --multi name=tokens.jsonl`, which writes a format-3 generation.
- `conformance/index/multi-ns_mvconf`: a format-3 generation `mvs-index` wrote, read by the Python reader, whose tok8
  rows equal the Python quantizer's byte for byte.

## 0.2.1

### Added

- Spec B.10 (new) and A.3.1: multi-vector fields in v2 generations. The `MVS_MVF1` object byte for byte, the
  `multi` record in `meta.json`, meta formats 3 and 4, the key under `blobs/mv/`, and how a search scores it. The
  old B.10 said a v2 generation holds dense fields only, which has not been true since the shard started writing
  `MVS_MVF1` (2026-11-23).
- `mvs_format.multivec`: writes and reads `MVS_MVF1` objects and scores MaxSim with the shard's float32 arithmetic;
  `mvs_format.search_multi` searches a multi-vector field over a generation and its log. The generation reader takes
  meta formats 3 and 4 and returns multi-vector values, and `python -m mvs_format check` verifies each field's object.
- `conformance/mvf1/`: an `MVS_MVF1` object and MaxSim scores written by the shard's own code (`gen.sh` rebuilds them).
- `mvs_format.search_sparse`: dot-product search over a sparse field (sparse values live only in the log).
- `mvs_format.STRUCTURES`: each vector kind (dense, sparse, multi-vector) with its scorer, the search function that
  answers it, the generation object that holds it, and a small fixture (documents, query, expected order) a consumer
  can round-trip and rank, so its CI fails by name when the format adds a kind it cannot handle.
  `mvs_format.TECHNIQUE_TAGS`: section 6.1's tag registry, checked against the spec's table.

## 0.2.0

### Changed

- The Python package imports as `mvs_format`, a name that cannot clash with another package called `mvs` in the
  same process. `import mvs` still works: it is an alias that gives the same package and the same submodules
  (`mvs.wal is mvs_format.wal`). The source moved from `python/mvs/` to `python/mvs_format/`.

### Added

- `docs/architecture.md`: the open projects MVS is built on, the state of each use, and measured numbers with their
  conditions.
- Spec B.8 and A.3.1: a BM25 field's record may name its analyzer (`"analyzer": "english"`); the `english` chain
  and its stopword list are written out, and A.7 gains the rule that the record and the index's schema agree.
- Spec A.3.1, A.7 and B.8: `bm25_declared` names the declared text fields a generation has no index of, and why, so a
  search over every text field knows its indexes are incomplete.
- `index/`, `mvs-index`: builds, appends to and searches v2 generations on a local disk or S3 with no server; the
  MVS shard's index code now lives here.
- `mvs-index plan`, `encode` and `finish`: a build in three steps, so the encode step can run in other processes or
  on other machines (`gen::plan`, `encode_partition`, `stage_write`, `stage_read`, `finish`). `--writer-uid` fixes
  the generation id; with it, the split build and `build --local` write the same bytes.
- `rq4` codes (spec B.4.6) and optional code copies, numeric code columns and footer copies (B.7.9), each read
  and verified by the Python reader too (`mvs.accel.verify`, run by `python -m mvs check`).
- `bench/`: a reproducible comparison with Lance, Parquet, Iceberg, Vortex and Arrow IPC.
- `mvs.postgres` and the `mvs-postgres` image (`sql/postgres/`): PostgreSQL reads a namespace in place, one view per
  collection with pgvector columns and a comment on every column; `python -m mvs postgres` prints the SQL for your
  own server. Through it, `postgres_fdw` (managed Postgres), Trino, ClickHouse and DuckDB read MVS too.
- `sql/e2e.py` and a CI job: every engine in `docs/sql/` answers the same checks as the Python reader.
- `mvs-postgres` serves a Mixpeek namespace through Mixpeek's SQL endpoint (`MIXPEEK_API`, `MIXPEEK_NAMESPACES`,
  `mvs.attach_mixpeek`), and `sql/e2e.py --mixpeek` checks every engine against the endpoint's answers.

### Fixed

- The `looker` extra installs `python-dateutil`, which buenavista imports and does not declare.

### Changed

- pyarrow is optional. `pip install mvs-format` installs the reader, the writer, exact search and
  `python -m mvs check` with numpy, msgpack, xxhash and zstandard only; `mvs.tables`, the connectors and Looker
  need `mvs-format[arrow]`, which every engine extra includes.

## 0.1.0 (2026-12-04)

The first release on PyPI (`pip install mvs-format`).

- The MVS storage format spec, 2.0-draft, and the SQL table mapping.
- `msf-read`, the standalone Rust reader and validator, with the v1 spec.
- `mvs`, the pure-Python reader, writer and search, with DuckDB, Polars, pandas, DataFusion and PyArrow
  connectors.

### Added

- LangChain vector store, `mvs.langchain.MVSVectorStore`, which passes LangChain's own conformance suite
  (`langchain-tests`): search, add, delete and get by id, sync and async.
- Looker: `mvs.lookml` generates LookML per collection, and `mvs.serve` is a read-only Postgres-wire endpoint for
  Looker's PostgreSQL dialect.
- `lifecycle/`: checks that compare Mixpeek and minipeek namespaces, read live and exported to Parquet, with the
  APIs that serve them, plus Looker's path through psycopg and pgjdbc.
- Daft, Hugging Face datasets, Spark, PyTorch and Ray connectors, each run in CI by the `engines` job.
- The Python reader reads compacted namespaces through their generation (meta.json, payload runs, id runs and
  rerank rows).
- The WAL running setsum (spec A.5.2). CI requires both readers to compute the same one.
- Conformance corpus: namespaces written by the MVS shard and by minipeek, and eight broken namespaces that every
  reader must refuse.
- Releases: a published GitHub release goes to PyPI by trusted publishing (`publish.yml`) and carries the
  conformance corpus, the spec and SHA256SUMS (`release-assets.yml`).

- The Rust reader reads from S3 and S3-compatible stores (`--s3-bucket`, `AWS_ENDPOINT_URL`).
- CI's `s3` job reads the conformance corpus over `s3://` from RustFS with both readers.

### Changed

- The Rust reader refuses an unknown op kind and a commit stored under another commit's key.
