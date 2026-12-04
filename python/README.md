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

Any v2 namespace, compacted or not ([`spec/format-v2.md`](../spec/format-v2.md) A.1). A namespace is its current
generation plus the write-ahead log past the generation's frontier.

- **The log:** every commit object, checked as the spec says (magic, version, xxh3-64 digest, frame CRCs, dense
  numbering, op kinds).
- **The generation** (`mvs/generation.py`):
  - `meta.json` is read through its chain entry's digest.
  - Payloads come from the payload runs (`MVS_PST2`).
  - Vectors come from the id runs (`MVS_IDX1`) and the cluster objects' rerank rows. Each row must carry the id
    asked for, and its vector comes back as float32 at f16 precision, which is how the generation stores it.
  - Every object and every page is checked against the digest that names it before it is decoded.

This reader shares no code with the Rust library, so it is a second, independent reader for conformance. Reading a
commit below the current generation's frontier is refused. A converted namespace's generation can hold rows that
were never commits, so the log alone can't rebuild an older state.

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
  minipeek, including two the shard compacted, which must read as their `expected.json` says. It also holds eight broken namespaces, each refused
  with the error code `cases.json` names. `reader/`, Mixpeek's Rust validator, runs on the same corpus.
- **The engines.** DuckDB, Polars, pandas, DataFusion, PyArrow datasets, Daft and Hugging Face datasets each answer
  a query in CI. The Spark and torch tests run wherever pyspark (with Java) or torch is installed.

- **Production.** A compacted namespace copied read-only from Mixpeek's production v2 bucket reads end to end: 407
  documents over a generation and 35 commits, queried in DuckDB. Its log's running setsum equals the one Mixpeek's
  Rust validator computes.

## License

Apache-2.0.
