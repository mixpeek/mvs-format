# Integrations

What reads MVS namespaces today, where the code lives, and what checks it. Every integration is part of the
`mvs-format` Python package, and each engine is an optional extra
(`pip install "mvs-format[duckdb,polars]"`). Each one reads one pinned commit and every collection at it, from a
local disk, `s3://`, `gs://` or `az://`. CI reads the whole conformance corpus over `s3://` from RustFS, an
S3-compatible store, with both readers; `gs://` is checked on Mixpeek's production namespaces (`lifecycle/`).

| Integration | Call | Extra | Checked by | Downloads/month* |
|---|---|---|---|---|
| pandas | `mvs.pandas(root, "notes")` | `pandas` | `test_pandas`; `lifecycle/check.py` on 7 Mixpeek namespaces and minipeek | 722M |
| PyArrow | `mvs.tables(ns)`, `mvs.dataset(root, "notes")` | (core) | `test_pyarrow_dataset`; every connector is built on it | 413M |
| LangChain | `mvs.langchain.MVSVectorStore(root, embedding, ...)` | `langchain` | LangChain's own `VectorStoreIntegrationTests` (25 tests), plus self-retrieval on a production namespace | 160M |
| DuckDB | `mvs.duckdb(root)`, `python -m mvs sql` | `duckdb` | `test_duckdb`; `lifecycle/check.py`: live and Parquet, equal to the API | 100M |
| Polars | `mvs.polars(root, "notes")` | `polars` | `test_polars`; `lifecycle/check.py` | 75M |
| Hugging Face datasets | `mvs.hf(root, "notes")` | `hf` | `test_hugging_face_datasets` (CI `engines`) | 64M |
| PyTorch | `mvs.torch(root, "notes", "e")` | `torch` | `test_torch` (CI `engines`) | 55M |
| Spark | `mvs.spark(spark, root, "notes")` | `spark` | `test_spark` (CI `engines`) | 48M |
| Ray Data | `mvs.ray(root, "notes")` | `ray` | `test_ray` (CI `engines`) | 17M |
| DataFusion | `mvs.datafusion(root)` | `datafusion` | `test_datafusion` | 0.7M |
| Daft | `mvs.daft(root, "notes")` | `daft` | `test_daft` (CI `engines`) | 0.5M |
| Looker | `python -m mvs lookml`, `python -m mvs serve` | `looker` | `lifecycle/looker.py`: every field, through psycopg and pgjdbc, on 7 Mixpeek namespaces and minipeek | n/a |

\* PyPI downloads in the last month for the engine's package (`pandas`, `pyarrow`, `langchain-core`, `duckdb`,
`polars`, `datasets`, `torch`, `pyspark`, `ray`, `datafusion`, `daft`), from pypistats.org on 2026-12-04. These
numbers include CI and mirror traffic, so read them as an order, not a count of users.

## By what they're for

- **Query in SQL:** DuckDB, DataFusion, Spark, and Looker through `mvs serve`; PostgreSQL, managed Postgres,
  Trino and ClickHouse through the `mvs-postgres` image ([`sql/`](sql/README.md)). In DuckDB a dense vector is
  `FLOAT[dim]`, so `array_cosine_similarity` works on it.
- **DataFrames:** pandas, Polars, Daft, PyArrow.
- **Retrieval for LLM apps:** LangChain (`as_retriever()`). Search is exact over the namespace's vectors. The
  matrix is read once per commit, and a query costs a head check plus a matrix product: 0.07 s median over 1,995
  vectors of 3,072 dimensions in `gs://`, against 4.05 s when every query re-read the namespace.
- **Training and batch:** PyTorch, Hugging Face datasets, Ray Data.

## Reading and writing

Every integration reads. Writing goes through `mvs.open(root).writer(ns)` (create-only commits) on a local plane.
LangChain's `add_texts` and `delete` use the same writer. A namespace in object storage is read only from this
package.

## Not yet

- A native DuckDB extension that searches the index.
- Flink, which Iceberg, Delta and Lance all integrate with. (Trino reads MVS through PostgreSQL: [`sql/trino.md`](sql/trino.md).)
- A LlamaIndex vector store. LlamaIndex keeps adapters in its own repository (`llama-index-integrations`), which is
  where an MVS adapter would go.
