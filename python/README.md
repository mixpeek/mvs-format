# mvs-format for Python

Read, write, query and search MVS namespaces in pure Python: the `.mvs` objects Mixpeek's vector store and
[minipeek](https://github.com/mixpeek/minipeek) write, on a local disk or straight from object storage.

```bash
pip install "mvs-format[duckdb] @ git+https://github.com/mixpeek/mvs-format#subdirectory=python"
```

```python
import mvs

con = mvs.duckdb("s3://my-bucket/mvs", vectors=True)       # every collection a view, one commit pinned
con.sql("SELECT topic, count(*) FROM notes GROUP BY 1")
con.sql("SELECT document_id FROM notes ORDER BY array_cosine_similarity(e, $q::FLOAT[1024]) DESC LIMIT 10")

mvs.polars("./plane", "notes")        # polars LazyFrame
mvs.pandas("./plane", "notes")        # pandas DataFrame
mvs.datafusion("./plane")             # DataFusion SessionContext, every collection registered
mvs.dataset("./plane", "notes")       # pyarrow.dataset.Dataset, for anything that takes Arrow
mvs.ray("./plane", "notes")           # Ray Dataset
mvs.daft("./plane", "notes")          # Daft DataFrame
mvs.hf("./plane", "notes")            # Hugging Face datasets.Dataset
mvs.spark(spark, "./plane", "notes")  # Spark DataFrame
mvs.torch("./plane", "notes", "e")    # torch Dataset of (vector, document_id)
mvs.search("./plane", "e", query_vector, k=10)   # exact vector search, no server

w = mvs.open("./plane").writer("ns_demo")        # write your own: create-only commits, numbered from 1
w.upsert("d1", {"collection_id": "c", "title": "red sofa"}, {"e": [0.1, 0.2, 0.3]})
w.commit()
```

```bash
python -m mvs ls ./plane          # namespaces, commits, collections
python -m mvs check ./plane       # every commit through every check: exit 0 clean, 1 problems, 2 no data
python -m mvs sql ./plane "SELECT * FROM notes LIMIT 5"
```

## What it reads

A namespace is its current generation plus the write-ahead log past the generation's frontier
([`spec/format-v2.md`](../spec/format-v2.md) A.1). This package reads the log: every commit object, checked
the way the spec says (magic, version, xxh3-64 digest, frame CRCs, dense numbering, op kinds), and folded into
documents at any commit you pin. That covers every namespace written by minipeek or by this package's
writer, and any Mixpeek namespace before its first compaction. A namespace with a compacted generation is refused
with `UnknownTag` until the generation reader in [`reader/`](../reader) lands. It is never read as if its log were
all of it.

Collections become Arrow tables as [`spec/sql-tables.md`](../spec/sql-tables.md) defines:

- **Columns:** `document_id`, `collection_id`, your fields at their own paths, then `metadata`, `_internal`,
  `_vectors` (when asked for) and `_extra`.
- **Vectors:** dense vectors are `fixed_size_list<float32>[dim]`, so DuckDB reads them as `FLOAT[dim]`.
- **Values that don't fit:** a value its column can't hold goes to `_extra` under its JSON pointer instead of
  being dropped.

## Checked against

- **The MVS shard's own encoder.** The shard wrote the commit objects in
  [`../conformance/shard`](../conformance/shard). This package decodes every one to the same ops, and
  re-encodes each uncompressed one to identical bytes.
- **The conformance corpus.** [`../conformance`](../conformance) holds namespaces from the shard and from
  minipeek, which must read as their `expected.json` says. It also holds eight broken namespaces, each refused
  with the error code `cases.json` names. `reader/`, Mixpeek's Rust validator, runs on the same corpus.
- **The engines.** DuckDB, Polars, pandas, DataFusion, PyArrow datasets, Daft and Hugging Face datasets each answer
  a query in CI. The Spark and torch tests run wherever pyspark (with Java) or torch is installed.

## License

Apache-2.0.
