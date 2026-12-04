# Lifecycle check: live, exported, and against the API

`check.py` reads one namespace two ways at the same moment and requires them to agree:

- through the API that serves it (Mixpeek, or minipeek), and
- through the SQL connectors in [`python/`](../python), straight from the stored `.mvs` objects, with no copy.

Then it exports every table to Parquet, reads the Parquet back in a fresh DuckDB, and requires it to hold exactly the
live rows and to agree with the API again. Polars and pandas must return the same rows per table.

```bash
pip install "mvs-format[duckdb,polars,pandas,cloud] @ git+https://github.com/mixpeek/mvs-format#subdirectory=python"

# Mixpeek: the namespace in your bucket, and Mixpeek's API
export MIXPEEK_API_KEY=...                              # read access to the namespace
export GOOGLE_APPLICATION_CREDENTIALS=...               # read access to the bucket (or AWS_* for s3://)
python lifecycle/check.py --store gs://<bucket>/<prefix> --namespace <namespace id> --api https://api.mixpeek.com

# minipeek: its store and its API
minipeek up --example --port 8088 &
python lifecycle/check.py --store ~/.minipeek/mvs --namespace <namespace id> --api http://127.0.0.1:8088
```

It writes nothing to the store or the API. The exit code is 0 when every check holds, 1 when one fails, and 2 when
a step could not run. It prints a JSON summary with each count.

## What "agree" means

For each row DuckDB returns, the API document with the same `document_id` must exist, and:

- **every stored value** is equal at the same path. A row is turned back into a document first: the columns
  tagged as JSON text (`mvs.encoding = json`) are decoded and `_extra` values are put back at their paths;
- **every vector** equals the API's vector, exactly, or after rounding to f16, the precision a compacted
  generation stores (the API returns the same f16 values).

The API adds fields when it answers a read (`vector_hydration_incomplete`, `searchable_at`, `_vectors`) and hides
the tenancy tags `_mvs_namespace` and `internal_id`. Those are not stored values and are not compared.
`_internal.last_accessed_at` changes on every read, so it moves between any two snapshots and is skipped.

Mixpeek keeps a bucket's objects in its own database, so its store holds no rows for them. They are counted as
`api_objects_not_in_store`. minipeek stores them as points of the namespace, and the check compares them with the
bucket objects endpoint. A document missing from the store fails the check every time.

## Results, 2026-12-04

Seven namespaces in Mixpeek's production store, read live over `gs://`, compared with `api.mixpeek.com`; and
minipeek's example namespace. Six of the Mixpeek namespaces hold a compacted generation plus 12 WAL commits above
it; the first holds only its generation.

| namespace | tables | rows | stored values equal, live | stored values equal, Parquet | vectors equal | bucket objects (in Mixpeek's database) | DuckDB open, s |
|---|---|---|---|---|---|---|---|
| Mixpeek A: e2e and system collections | 12 | 141 | 3,898 of 3,898 | 3,898 of 3,898 | 14 of 14 | 3 | 3.6 |
| Mixpeek B: read benchmark | 5 | 211 | 7,023 of 7,023 | 7,023 of 7,023 | 100 of 100 | 105 | 4.1 |
| Mixpeek C: engine reads | 6 | 54 | 1,743 of 1,743 | 1,743 of 1,743 | 25 of 25 | 25 | 3.7 |
| Mixpeek D: Studio e2e | 5 | 68 | 1,912 of 1,912 | 1,912 of 1,912 | none stored | 29 | 3.3 |
| Mixpeek E: OCR proof | 3 | 6 | 157 of 157 | 157 of 157 | none stored | 2 | 2.9 |
| Mixpeek F: clustering probe | 1 | 2 | 38 of 38 | 38 of 38 | none stored | 0 | 3.0 |
| Mixpeek G: wildlife video | 5 | 2,909 | 111,431 of 111,431 | 111,431 of 111,431 | 1,995 of 1,995 | 836 | 10.1 |
| minipeek example | 2 | 24 | 228 of 228 | 228 of 228 | 12 of 12 | 12, compared | 0.4 |

Every Parquet file held exactly its table's live rows (`EXCEPT ALL` empty both ways), and Polars and pandas returned
the same document ids as DuckDB for every table. "DuckDB open" is the time from `mvs.duckdb(...)` to every
collection being a view, over the network from a laptop.

CI runs the minipeek leg on every push (`.github/workflows/ci.yml`, job `lifecycle`).
