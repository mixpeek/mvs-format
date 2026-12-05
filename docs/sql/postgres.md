# Query MVS from PostgreSQL

PostgreSQL reads an MVS namespace in place: each collection is a view, each query reads the namespace's newest
commit, and nothing is copied into the database. Dense vectors are pgvector columns.

## Run the image

```bash
docker build -f sql/postgres/Dockerfile -t mvs-postgres .        # from the repository root
docker run -d --name mvs-postgres -p 5432:5432 \
  -e POSTGRES_PASSWORD=change-me \
  -e MVS_ROOT=/data -v "$PWD/plane:/data:ro" \
  -e MVS_READER_PASSWORD=reader-secret \
  mvs-postgres
```

On first start it installs PL/Python, pgvector and the `mvs` schema, attaches every namespace under `MVS_ROOT`
(or those named in `MVS_NAMESPACES`, comma separated) as one schema each, and creates the read-only role
`mvs_reader` when `MVS_READER_PASSWORD` is set. `MVS_ROOT` may also be `s3://`, `gs://` or `az://` with the usual
credentials in the environment (the checked runs use a local directory).

```bash
psql "host=localhost user=mvs_reader password=reader-secret dbname=postgres"
```

```sql
SELECT table_schema, table_name, column_name, data_type, column_description FROM mvs.columns;

SELECT document_id, title FROM ns_77046edabf.docs WHERE n BETWEEN 10 AND 12;

SELECT document_id, embedding <=> (SELECT embedding FROM ns_77046edabf.docs WHERE document_id = 'd7') AS distance
FROM ns_77046edabf.docs ORDER BY distance LIMIT 10;
```

## On your own PostgreSQL

The server needs `plpython3u` (package `postgresql-plpython3-<version>`), pgvector, and the Python package in the
server's Python: `pip install "mvs-format[postgres,cloud]"`. Then as a superuser:

```bash
python -m mvs postgres /path/to/plane --namespace ns_... --schema products | psql
```

or inside the database:

```sql
CREATE EXTENSION IF NOT EXISTS plpython3u;
CREATE EXTENSION IF NOT EXISTS vector;
DO $$ import mvs.postgres; mvs.postgres.install(plpy) $$ LANGUAGE plpython3u;
SELECT mvs.attach('gs://bucket/mvs', 'ns_...', 'products');
SELECT mvs.grant_reader('analyst');
```

## From a managed Postgres

RDS, Aurora, Cloud SQL, AlloyDB, Azure Database, Supabase and Neon don't allow PL/Python, but all of them allow
`postgres_fdw` and pgvector. Point it at an `mvs-postgres` server:

```sql
CREATE EXTENSION IF NOT EXISTS postgres_fdw;
CREATE EXTENSION IF NOT EXISTS vector;
CREATE SERVER mvs FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host 'mvs-postgres.internal', port '5432', dbname 'postgres');
CREATE USER MAPPING FOR CURRENT_USER SERVER mvs OPTIONS (user 'mvs_reader', password 'reader-secret');
CREATE SCHEMA products;
IMPORT FOREIGN SCHEMA products FROM SERVER mvs INTO products;
```

The foreign tables keep their pgvector types, so the same `ORDER BY embedding <=> ...` works.

## Types

| MVS (Arrow) | PostgreSQL |
|---|---|
| utf8 | `text` |
| int64 | `bigint` |
| float64 | `double precision` |
| bool | `boolean` |
| timestamp | `timestamptz` |
| date | `date` |
| list of strings, integers, floats, booleans | `text[]`, `bigint[]`, `double precision[]`, `boolean[]` |
| JSON-tagged text (`metadata`, `_extra`, untyped objects), structs, other lists | `jsonb` |
| dense vector of dimension d | `vector(d)` |
| sparse and multi-vector | `jsonb` |

## Checked

`python sql/e2e.py PLANE` checks this page's paths (the image with psycopg, and `postgres_fdw` from a second server)
against the Python reader; see [README.md](README.md#checked-on-every-engine).
