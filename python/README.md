# mvs-format for Python

Read, write, query and search MVS namespaces in pure Python: the `.mvs` objects Mixpeek's vector store and
[minipeek](https://github.com/mixpeek/minipeek) write, on a local disk or straight from object storage.

```bash
pip install "mvs-format[duckdb]"
```

The base install (`pip install mvs-format`) reads, writes, searches and checks namespaces with no pyarrow. Arrow
tables and every connector need pyarrow: `mvs-format[arrow]`, or any engine extra, which includes it.

The package imports as `mvs_format`. `import mvs` gives the same package (the name before 0.2.0), so existing code
keeps working; new code should import `mvs_format`, which cannot clash with another package named `mvs`.

```python
import mvs_format as mvs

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

### LangChain

```python
from mvs.langchain import MVSVectorStore

store = MVSVectorStore("./plane", embedding=my_embeddings, namespace="ns_docs")
store.add_texts(["the dog sleeps"], metadatas=[{"topic": "pets"}])
store.as_retriever(search_kwargs={"k": 4, "filter": {"topic": "pets"}}).invoke("where is the dog")

# a namespace Mixpeek wrote, read only, with the model that embedded it and the vector's field name
MVSVectorStore("gs://bucket/mvs", embedding=e5, namespace="ns_x", vector="text_extractor_v1_embedding")
```

It passes LangChain's own vector store suite (`langchain-tests`). Search is exact, and the vectors are read once per
commit.

### Looker

Looker has no DuckDB dialect; it connects to DuckDB over the Postgres wire protocol with its PostgreSQL 9.5+
dialect, as it does for MotherDuck. `mvs` gives it both halves:

```bash
pip install "mvs-format[looker] @ git+https://github.com/mixpeek/mvs-format#subdirectory=python"
python -m mvs lookml gs://bucket/mvs --namespace ns_x --out ./lookml --connection mvs   # views and a model
MVS_PG_PASSWORD=... python -m mvs serve gs://bucket/mvs --namespace ns_x \
    --host 0.0.0.0 --port 5433 --password-env MVS_PG_PASSWORD --refresh 60
```

In Looker, add a connection named `mvs`: dialect PostgreSQL 9.5+, the endpoint's host and port, database `mvs`,
any user name and the password. Put the generated files in a LookML project.

- **The LookML.** A view per collection, named for it, with a field per column: numbers, strings, yes/no for
  booleans, a time dimension group for timestamps, dates and ISO-8601 strings (`created_at`), one field per member of
  a struct (`_internal.created_at`), lists of scalars comma separated, and other lists and JSON columns as JSON
  text. `document_id` is the primary key, and each view has a Count measure and an explore. Vectors are left out.
- **The endpoint** (`mvs.serve`, built on [buenavista](https://github.com/jwills/buenavista)) answers from Arrow
  tables in its own process. After they load, DuckDB's file and network access is off and its configuration
  locked, and only SELECT, EXPLAIN, SET and transaction statements run, so a client can read the
  namespace and nothing else. It listens on 127.0.0.1 unless given a password. It reads one commit at start; with
  `--refresh N` it moves to the newest commit, checked at most every N seconds. It runs in UTC, the zone MVS writes.
  Looker's `TO_CHAR` timeframes are translated to DuckDB with sqlglot.
- **Checked** by [`lifecycle/looker.py`](https://github.com/mixpeek/mvs-format/blob/main/lifecycle/looker.py): every field's explore query, through psycopg and
  through pgjdbc (Looker's driver), equals the same grouping computed in Python from the Arrow table.

## What it reads

Any v2 namespace, compacted or not ([`spec/format-v2.md`](https://github.com/mixpeek/mvs-format/blob/main/spec/format-v2.md) A.1). A namespace is its current
generation plus the write-ahead log past the generation's frontier.

- **The log:** every commit object, checked as the spec says (magic, version, xxh3-64 digest, frame CRCs, dense
  numbering, op kinds).
- **The generation** (`mvs/generation.py`):
  - `meta.json` is read through its chain entry's digest.
  - Payloads come from the payload runs (`MVS_PST2`).
  - Vectors come from the id runs (`MVS_IDX1`) and the cluster objects' rerank rows. Each row must carry the id
    asked for, and its vector comes back as float32 at f16 precision, which is how the generation stores it.
  - Multi-vector fields come from their `MVS_MVF1` objects (`mvs_format/multivec.py`, spec B.10) as float32
    `n_tokens x dim` arrays, the exact floats the object stores.
  - Every object and every page is checked against the digest that names it before it is decoded.

This reader shares no code with the Rust library, so it is a second, independent reader for conformance. Reading a
commit below the current generation's frontier is refused. A converted namespace's generation can hold rows that
were never commits, so the log alone can't rebuild an older state.

Collections become Arrow tables as [`spec/sql-tables.md`](https://github.com/mixpeek/mvs-format/blob/main/spec/sql-tables.md) defines:

- **Columns:** `document_id`, `collection_id`, your fields at their own paths, then `metadata`, `_internal`,
  `_vectors` (when asked for) and `_extra`.
- **Vectors:** dense vectors are `fixed_size_list<float32>[dim]`, so DuckDB reads them as `FLOAT[dim]`.
  Multi-vector values are `list<fixed_size_list<float32>[dim]>`.
- **Values that don't fit:** a value its column can't hold goes to `_extra` under its JSON pointer instead of
  being dropped.

## Multi-vector fields

A multi-vector (late interaction) value is one vector per token or image patch, as ColBERT and ColPali make. Write
it as a 2-D array; it is stored in the log as `Multi` and, once compacted, in the field's `MVS_MVF1` object.

```python
import numpy as np
import mvs_format as mvs
from mvs_format import multivec

w = mvs.open("./plane").writer("ns_demo")
w.upsert("page-1", {"title": "invoice"}, {"colbert": np.random.rand(40, 128).astype("float32")})
w.commit()
mvs.search_multi("./plane", "colbert", query_tokens, k=10)   # exhaustive MaxSim, [(id, score, payload)]

obj, sections = multivec.encode([("page-1", tokens)])        # an MVS_MVF1 object, ids sorted
field = multivec.MultiField(obj, multivec.multi_ref(key, obj, sections))
field.tokens("page-1"); field.search(query_tokens, k=10)
multivec.maxsim(query_tokens, doc_tokens)
```

Scores are the shard's: a row still in the log scores its exact floats, a row in a generation scores its int8
rows, and both use the shard's float32 arithmetic in the shard's order, so they agree bit for bit.

ColPali and ColQwen page patches are stored and scored the same way as ColBERT tokens. For a field too large to scan,
MUVERA (spec B.10.7) gives each row one dense encoding that finds candidates, and MaxSim ranks them:

```python
from mvs_format import muvera

p = muvera.Params(dim=128, k_sim=4, d_proj=16, reps=20, seed=1)
mvs.search_multi("./plane", "colpali", query_tokens, k=10, muvera=p, candidates=100)
mvs.search_multi("./plane", "colpali", query_tokens, k=10, candidate_ids=["page-1", "page-7"])
muvera.fde(page_patches, p, query=False)   # the dense vector, for any dense index (pgvector, DuckDB VSS)
```

The encodings are bit for bit those of `mvs-index`'s Rust `muvera` module (`conformance/muvera/vectors.json`).

## Checked against

- **The MVS shard's own encoder.** The shard wrote the commit objects in
  [`../conformance/shard`](https://github.com/mixpeek/mvs-format/tree/main/conformance/shard). This package decodes every one to the same ops, and
  re-encodes each uncompressed one to identical bytes. The shard's multi-vector encoder and scorer wrote
  [`../conformance/mvf1`](https://github.com/mixpeek/mvs-format/tree/main/conformance/mvf1): this package writes
  the same object byte for byte from the same tokens, reads it back exactly, and gives the same MaxSim scores bit for
  bit.
- **The conformance corpus.** [`../conformance`](https://github.com/mixpeek/mvs-format/tree/main/conformance) holds namespaces from the shard and from
  minipeek, including two the shard compacted, which must read as their `expected.json` says. It also holds eight broken namespaces, each refused
  with the error code `cases.json` names. `reader/`, Mixpeek's Rust validator, runs on the same corpus.
- **The engines.** DuckDB, Polars, pandas, DataFusion, PyArrow datasets, Daft and Hugging Face datasets each answer
  a query in CI. The Spark and torch tests run wherever pyspark (with Java) or torch is installed.

- **Production.** A compacted namespace copied read-only from Mixpeek's production v2 bucket reads end to end: 407
  documents over a generation and 35 commits, queried in DuckDB. Its log's running setsum equals the one Mixpeek's
  Rust validator computes.

## License

Apache-2.0.
