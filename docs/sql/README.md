# Query MVS with SQL

An MVS namespace is a prefix of objects in a bucket or a directory. SQL engines query it where it lives: nothing is
copied into a database, and each query reads the namespace's newest commit. Every collection is a table with one row
per document, laid out by [`spec/sql-tables.md`](../../spec/sql-tables.md), and dense vectors are typed vectors you
rank with SQL.

## Which engine, and how

| Engine | How it reads MVS | Vector search in SQL | Page |
|---|---|---|---|
| PostgreSQL | the `mvs-postgres` image (stock Postgres 17, PL/Python, pgvector), or `python -m mvs postgres` on your own Postgres | `ORDER BY embedding <=> '[...]'` | [postgres.md](postgres.md) |
| Managed PostgreSQL (RDS, Cloud SQL, Supabase, Neon, Azure) | `postgres_fdw` to an `mvs-postgres` server | yes, with pgvector on your side | [postgres.md](postgres.md#from-a-managed-postgres) |
| DuckDB | in process from Python (`mvs.duckdb`), or the `postgres` extension against `mvs-postgres` | `array_cosine_distance` | [duckdb.md](duckdb.md) |
| Trino and Starburst | the PostgreSQL connector against `mvs-postgres` | no (Trino has no vector type) | [trino.md](trino.md) |
| ClickHouse | the `postgresql()` table function or `PostgreSQL` table engine against `mvs-postgres` | no | [clickhouse.md](clickhouse.md) |
| MariaDB (and MySQL clients and drivers, through it) | the CONNECT engine over ODBC against `mvs-postgres` | no | [mariadb.md](mariadb.md) |
| Spark (Databricks, EMR, Dataproc) | the JDBC source against `mvs-postgres`, or in process from Python | no | [spark.md](spark.md) |
| DataFusion, Polars, pandas, Spark, Ray, Daft | in process from Python | in DataFusion and Spark through SQL arrays | [../integrations.md](../integrations.md) |
| psql, DBeaver, Metabase, Superset, Grafana, Tableau, any Postgres driver | connect to `mvs-postgres` as to any Postgres | pgvector operators | [postgres.md](postgres.md) |
| A Mixpeek namespace | `mvs-postgres` with `MIXPEEK_API` and `MIXPEEK_NAMESPACES`, through Mixpeek's SQL endpoint with your key | in Mixpeek retrievers | [postgres.md](postgres.md#a-mixpeek-namespace) |
| Looker | `python -m mvs serve` (Postgres wire) and generated LookML | no | [../../python/mvs_format/looker.py](../../python/mvs_format/looker.py) |

Cloud warehouses, by their own federation features against `mvs-postgres` (or a Mixpeek namespace through it).
These follow each vendor's documented feature and have not been run here, since each needs a paid account:

| Warehouse | Path |
|---|---|
| Databricks | Lakehouse Federation: a PostgreSQL connection to `mvs-postgres`, then a foreign catalog |
| BigQuery | `EXTERNAL_QUERY` over a Cloud SQL for PostgreSQL connection, where `postgres_fdw` imports `mvs-postgres`'s schemas |
| Redshift | federated query over an RDS or Aurora PostgreSQL database, where `postgres_fdw` imports `mvs-postgres`'s schemas |
| Snowflake | no PostgreSQL federation; a Python UDTF with an external access integration that calls Mixpeek's SQL endpoint, or Trino with its Snowflake connector |

MySQL has no engine that reads another kind of database, so it needs a copy; MariaDB does it in place
([mariadb.md](mariadb.md)).

## Checked on every engine

[`sql/e2e.py`](../../sql/e2e.py) starts each engine in Docker against one plane and checks, for every collection,
the row count, the first ids in order, `SELECT *` across every column type, and the nearest neighbours of one
document's vector, each against the Python reader's answer. Result on 2026-12-05, minipeek's conformance namespace
(`conformance/minipeek`, 295 documents with 256-d and 8-d vectors), PostgreSQL 17.12, Trino 484, ClickHouse 26.11,
DuckDB 2.0.1:

| Engine | Checks | Slowest check |
|---|---|---|
| PostgreSQL (`mvs-postgres`, psycopg) | 4 of 4 | 570 ms (first read of the namespace) |
| PostgreSQL through `postgres_fdw` | 4 of 4 | 539 ms |
| Trino, PostgreSQL connector | 3 of 3 | 3.5 s |
| ClickHouse, `postgresql()` | 3 of 3 | 1.0 s |
| MariaDB 11, CONNECT over ODBC | 3 of 3 | (added 2026-12-06) |
| Spark 4.3, JDBC | 3 of 3 | (added 2026-12-06) |
| DuckDB, `postgres` extension | 4 of 4 | 622 ms |
| DuckDB in process | 4 of 4 | 9 ms |

Run it yourself: `python sql/e2e.py PLANE [--namespace NS]`.

The same checks against a Mixpeek namespace on api.mixpeek.com (`sql/e2e.py --mixpeek`, 2026-12-06, a namespace
minipeek pushed with `import-mvs`): PostgreSQL, `postgres_fdw`, Trino, ClickHouse and DuckDB's `postgres` extension
3 of 3 each, every answer equal to Mixpeek's SQL endpoint.

## For agents

The database describes itself. Every view, and every column of it, has a comment saying what it holds and how to use
it (vectors say which operator ranks them). Ask Postgres:

```sql
SELECT table_schema, table_name, column_name, data_type, column_description FROM mvs.columns;
```

or `\d+ schema.collection` in psql. `information_schema.columns` lists the same columns for any client.

## How it stays read only

- The views read through functions whose namespace path is fixed when you attach it. `mvs.attach`, which takes a
  path, can be run only by the database owner, so a reader cannot make the server read anything else.
- `mvs-postgres` makes a role, `mvs_reader`, that can only `SELECT` the attached views, with
  `default_transaction_read_only` on. Give clients that role.
- Mount the plane read only (`-v ./plane:/data:ro`) or give the server object-store credentials that can only read
  the namespace's prefix.

## Questions

**Does it copy my data into Postgres?** No. A query calls the collection's function, which reads the namespace's
objects at the newest commit; the Postgres backend keeps the decoded commit in memory until a newer one appears.

**What does a query see while the namespace takes writes?** The newest commit when the query runs (checked at most
once a second per connection). A whole query sees one commit.

**Does a new collection appear on its own?** Run `SELECT mvs.attach(root, namespace)` again; existing views keep
working without it.

**How large a namespace can it serve?** Each Postgres connection decodes the collections it queries into memory, so
size it like a working set: a few million rows on a normal instance. Filters run in Postgres after the read; pushing
them into MVS's indexes is next.

**Does this work with Mixpeek?** Yes, three ways. `mvs-postgres` serves a Mixpeek namespace through Mixpeek's SQL
endpoint with your key ([postgres.md](postgres.md#a-mixpeek-namespace)). A namespace on a dedicated plane whose
bucket is yours is read in place like any plane. Exports in the MVS format (`POST /v1/collections/{id}/export`,
`"export_format": "mvs"`) unpack into a plane this reads.
