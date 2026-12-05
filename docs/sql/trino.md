# Query MVS from Trino

Trino reads MVS through its PostgreSQL connector, pointed at an [`mvs-postgres`](postgres.md) server. Nothing is
copied: each Trino query reaches the server, which reads the namespace's newest commit. Starburst uses the same
connector.

`etc/catalog/mvs.properties`:

```properties
connector.name=postgresql
connection-url=jdbc:postgresql://mvs-postgres.internal:5432/postgres
connection-user=mvs_reader
connection-password=reader-secret
```

```sql
SHOW SCHEMAS FROM mvs;                      -- one schema per attached namespace
SHOW TABLES FROM mvs.ns_77046edabf;         -- one table per collection
SELECT count(*), max(n) FROM mvs.ns_77046edabf.docs;
SELECT d.title, o.total FROM mvs.ns_77046edabf.docs d JOIN hive.sales.orders o ON o.doc = d.document_id;
```

Trino has no vector type, so the connector skips pgvector columns; rank in PostgreSQL or DuckDB, and join the result
in Trino. Checked by `sql/e2e.py` ([README.md](README.md#checked-on-every-engine)).
