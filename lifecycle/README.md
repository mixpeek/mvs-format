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

## Looker

`looker.py` checks Looker's path to a namespace: the LookML `mvs.lookml` generates, and `mvs.serve`, the Postgres-wire
endpoint Looker's PostgreSQL 9.5+ dialect connects to.

```bash
pip install "mvs-format[looker,cloud] @ git+https://github.com/mixpeek/mvs-format#subdirectory=python" lkml "psycopg[binary]"
curl -sfO https://repo1.maven.org/maven2/org/postgresql/postgresql/42.7.4/postgresql-42.7.4.jar   # Looker's driver
python lifecycle/looker.py --store gs://<bucket>/<prefix> --namespace <namespace id> --jdbc postgresql-42.7.4.jar
```

- Every generated file parses as LookML, each collection has a view and an explore, and every column but the vectors
  is a field.
- For every field, it sends the query Looker sends when you pick that field and Count in an explore, with each
  timeframe of a time field (time, date, week, month, quarter, year) written the way Looker's PostgreSQL dialect
  writes it. The query runs through psycopg and through pgjdbc's prepared statements. Each answer must equal the same
  grouping computed in Python from the Arrow table, with no DuckDB in the comparison. A count and a primary-key filter
  per view run the same way.
- pgjdbc's `DatabaseMetaData.getColumns`, which Looker's schema browser reads, lists every view and its columns. It
  leaves out struct and list columns, because pgjdbc's catalog query joins `pg_type`, which has no row for them;
  Looker reaches those through the generated fields, which the queries above cover.
- The endpoint refuses a wrong password, `DROP VIEW`, `CREATE TABLE`, `read_csv` of a local file and
  `SET enable_external_access`.

It writes nothing to the store. The exit code is 0 when every check holds, 1 when one fails, and 2 when a step could
not run.

### Results, 2026-12-04

The same seven production namespaces, read live over `gs://`, and minipeek's example namespace. No Looker instance
was used: the checks stand in for it with Looker's own JDBC driver and the SQL its PostgreSQL dialect writes.

| namespace | views | fields | queries | equal through psycopg | equal through pgjdbc | views in pgjdbc's metadata | endpoint open, s |
|---|---|---|---|---|---|---|---|
| Mixpeek A | 12 | 513 | 537 | 537 | 537 | 12 | 3.5 |
| Mixpeek B | 5 | 250 | 260 | 260 | 260 | 5 | 2.1 |
| Mixpeek C | 6 | 262 | 274 | 274 | 274 | 6 | 2.0 |
| Mixpeek D | 5 | 262 | 272 | 272 | 272 | 5 | 1.9 |
| Mixpeek E | 3 | 152 | 158 | 158 | 158 | 3 | 1.9 |
| Mixpeek F | 1 | 45 | 47 | 47 | 47 | 1 | 1.9 |
| Mixpeek G | 5 | 225 | 235 | 235 | 235 | 5 | 3.2 |
| minipeek example | 1 | 12 | 14 | 14 | 14 | 1 | 0.3 |

Against minipeek, `python -m mvs serve --refresh 1` answered `psql` with 12 documents, minipeek's API wrote a 13th,
and the next query counted 13 and returned the new document. CI runs the minipeek leg with pgjdbc on every push
(`.github/workflows/ci.yml`, job `lifecycle`).

Before these runs the check found two faults, both fixed. Timeframes came out in the host's zone, because the
endpoint set UTC on its own connection and not on the sessions'. A list of objects came out as Python's spelling of
it, and it is now JSON text.
