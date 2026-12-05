# Query MVS from ClickHouse

ClickHouse reads MVS through its PostgreSQL integration, pointed at an [`mvs-postgres`](postgres.md) server.
Nothing is copied into ClickHouse.

One query:

```sql
SELECT count(), max(n)
FROM postgresql('mvs-postgres.internal:5432', 'postgres', 'docs', 'mvs_reader', 'reader-secret', 'ns_77046edabf');
```

A table you can name in every query:

```sql
CREATE TABLE mvs_docs (document_id String, title Nullable(String), n Nullable(Int64))
ENGINE = PostgreSQL('mvs-postgres.internal:5432', 'postgres', 'docs', 'mvs_reader', 'reader-secret', 'ns_77046edabf');
```

or a whole namespace as a database:

```sql
CREATE DATABASE mvs ENGINE = PostgreSQL('mvs-postgres.internal:5432', 'postgres', 'mvs_reader', 'reader-secret', 'ns_77046edabf');
```

The table function is checked by `sql/e2e.py` ([README.md](README.md#checked-on-every-engine)); the table and database engines were run by hand on 2026-12-05 (295 rows each).
