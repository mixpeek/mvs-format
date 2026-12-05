# Query MVS from DuckDB

## In process, from Python

```python
import mvs

con = mvs.duckdb("gs://bucket/mvs", "ns_...", vectors=True)   # every collection is a view
con.sql("SELECT brand, count(*) FROM products GROUP BY 1")
con.sql("""
    SELECT document_id, array_cosine_distance(embedding, (SELECT embedding FROM products WHERE document_id = 'p1')) AS d
    FROM products ORDER BY d LIMIT 10
""")
```

Dense vectors are `FLOAT[dim]`, so `array_cosine_distance`, `array_distance` and `array_inner_product` rank them.
`pip install "mvs-format[duckdb,cloud]"`.

## From the DuckDB CLI or any DuckDB client

Through DuckDB's `postgres` extension and an [`mvs-postgres`](postgres.md) server:

```sql
INSTALL postgres; LOAD postgres;
ATTACH 'host=mvs-postgres.internal dbname=postgres user=mvs_reader password=reader-secret' AS mvs (TYPE postgres, READ_ONLY);
SELECT count(*) FROM mvs.ns_77046edabf.docs;
SELECT document_id FROM mvs.ns_77046edabf.docs
ORDER BY list_cosine_distance(CAST(b AS FLOAT[]), (SELECT CAST(b AS FLOAT[]) FROM mvs.ns_77046edabf.docs WHERE document_id = 'd7'))
LIMIT 5;
```

The extension reads pgvector columns as text; `CAST(col AS FLOAT[])` makes them lists. A native DuckDB extension
that searches the MVS index is planned.

Both paths are checked by `sql/e2e.py` ([README.md](README.md#checked-on-every-engine)).
