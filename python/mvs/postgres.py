"""MVS collections as PostgreSQL views, read in place.

A stock PostgreSQL with PL/Python (`plpython3u`) and pgvector reads a namespace where it lives. Each collection becomes
a view over a set-returning function; the function reads the namespace's objects at its newest commit (local disk,
s3://, gs://, az://) and returns the collection's rows. Nothing is copied into Postgres. Because it is a real Postgres,
everything that speaks to Postgres reaches the namespace through it: psql, every driver and BI tool, `postgres_fdw`
from another Postgres (RDS, Cloud SQL, Supabase, Neon), Trino's and ClickHouse's PostgreSQL connectors, and DuckDB's
`postgres` extension.

In SQL, as a superuser, once per namespace:

    CREATE EXTENSION IF NOT EXISTS plpython3u;
    CREATE EXTENSION IF NOT EXISTS vector;
    DO $$ import mvs.postgres; mvs.postgres.install(plpy) $$ LANGUAGE plpython3u;   -- the mvs schema and mvs.attach
    SELECT mvs.attach('gs://bucket/mvs', 'ns_...', 'products_ns');                     -- one view per collection

or from the shell, to print the same statements: `python -m mvs postgres ROOT [--namespace NS] [--schema S]`.

Dense vectors are pgvector `vector(dim)` columns, so `ORDER BY embedding <=> '[...]' LIMIT 10` ranks in plain SQL.
Every view and column carries a comment (`\\d+`, `obj_description`, `col_description`), and the `mvs.columns` view
lists them with their types, so a person or an agent can learn the namespace from the database itself.
"""

from __future__ import annotations

import json
import time
from datetime import date, datetime

import pyarrow as pa

from .namespace import open as open_plane
from .table import tables as _tables

# Reads per (root, namespace): the Arrow tables at one commit, and when the head was last checked.
_CACHE: dict = {}
REFRESH = 1.0  # seconds between head checks; a query inside the window answers from the commit already read


def ident(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def literal(s: str) -> str:
    return "'" + str(s).replace("'", "''") + "'"


def pg_type(t: pa.DataType, meta: dict | None = None) -> str:
    meta = meta or {}
    if meta.get(b"mvs.encoding") == b"json":
        return "jsonb"
    if pa.types.is_boolean(t):
        return "boolean"
    if pa.types.is_integer(t):
        return "bigint"
    if pa.types.is_floating(t):
        return "double precision"
    if pa.types.is_decimal(t):
        return "numeric"
    if pa.types.is_timestamp(t):
        return "timestamptz"
    if pa.types.is_date(t):
        return "date"
    if pa.types.is_string(t) or pa.types.is_large_string(t):
        return "text"
    if pa.types.is_list(t) or pa.types.is_large_list(t):
        vt = t.value_type
        if pa.types.is_string(vt):
            return "text[]"
        if pa.types.is_integer(vt):
            return "bigint[]"
        if pa.types.is_floating(vt):
            return "double precision[]"
        if pa.types.is_boolean(vt):
            return "boolean[]"
    return "jsonb"  # structs, lists of objects, anything else: JSON


def columns(t: pa.Table) -> list[tuple[str, str, str, str]]:
    """(column, Postgres type, Arrow path, description) for each column of a collection's table. Each dense vector
    index becomes a `vector(dim)` column named after the index; other vector kinds become jsonb."""
    out = []
    names = {f.name for f in t.schema}
    for f in t.schema:
        if f.name != "_vectors":
            out.append((f.name, pg_type(f.type, f.metadata), f.name, _describe(f)))
            continue
        for v in f.type:
            md = v.metadata or {}
            col = v.name if v.name not in names else f"vector_{v.name}"
            if md.get(b"kind") == b"dense" and md.get(b"dim"):
                dim = int(md[b"dim"])
                out.append((col, f"vector({dim})", f"_vectors.{v.name}",
                            f"Dense vector of index {v.name}, {dim} dimensions. Rank with ORDER BY {col} <=> '[...]' "
                            f"(cosine distance), <-> (L2) or <#> (negative inner product)."))
            else:
                out.append((col, "jsonb", f"_vectors.{v.name}", f"Vector of index {v.name} as JSON ({md.get(b'kind', b'?').decode()})."))
    return out


def _describe(f: pa.Field) -> str:
    fixed = {
        "document_id": "The document's id, unique in the collection. Mixpeek's API shows it at the top level.",
        "collection_id": "The id of the collection the document belongs to.",
        "metadata": "The document's metadata object as JSON, at the path the caller supplied it.",
        "_internal": "Fields Mixpeek derived (lineage, processing, provenance) as JSON or a record.",
        "_extra": "Values the declared columns could not hold, as a JSON object keyed by JSON pointer (\"/brand\").",
    }
    if f.name in fixed:
        return fixed[f.name]
    json_text = (f.metadata or {}).get(b"mvs.encoding") == b"json"
    return f"Field {f.name} of the document payload" + (" (JSON)." if json_text else ".")


def tables(root, namespace: str | None = None, refresh: float = REFRESH) -> tuple[str, int, dict[str, pa.Table]]:
    """(namespace id, commit, tables) at the newest commit, read once per commit and kept for the process (a
    Postgres backend keeps it for its connection)."""
    key = (str(root), namespace)
    hit = _CACHE.get(key)
    now = time.monotonic()
    if hit and now - hit["checked"] < refresh:
        return hit["ns"], hit["head"], hit["tables"]
    ns = open_plane(root).namespace(namespace)
    head = ns.head()
    if hit and hit["head"] == head:
        hit["checked"] = now
        return hit["ns"], head, hit["tables"]
    ts = _tables(ns, at=head, vectors=True)
    _CACHE[key] = {"ns": ns.id, "head": head, "tables": ts, "checked": now}
    return ns.id, head, ts


def _cell(v, typ: str):
    if v is None:
        return None
    if typ == "jsonb":
        return v if isinstance(v, str) else json.dumps(v, default=str)
    if typ.startswith("vector("):
        return "[" + ",".join(repr(float(x)) for x in v) + "]"
    if isinstance(v, (datetime, date)):
        return v.isoformat()
    return v


def rows(root, namespace: str | None, collection: str):
    """The collection's rows, as dicts keyed by column, for its set-returning function."""
    _, _, ts = tables(root, namespace)
    t = ts.get(collection)
    if t is None:
        return []
    cols = columns(t)
    data = t.to_pydict()
    vecs = data.pop("_vectors", None)
    out = []
    for i in range(t.num_rows):
        r = {}
        for col, typ, path, _ in cols:
            if path.startswith("_vectors."):
                v = (vecs[i] or {}).get(path.split(".", 1)[1]) if vecs else None
            else:
                v = data[path][i]
            r[col] = _cell(v, typ)
        out.append(r)
    return out


def ddl(root, namespace: str | None = None, schema: str | None = None) -> list[str]:
    """The statements that make one view per collection of the namespace in `schema` (default: the namespace id),
    each over a function reading the namespace in place, with comments on views and columns."""
    ns_id, head, ts = tables(root, namespace, refresh=0)
    schema = schema or ns_id
    s = ident(schema)
    out = [f"CREATE SCHEMA IF NOT EXISTS {s}"]
    out.append(f"COMMENT ON SCHEMA {s} IS {literal(f'MVS namespace {ns_id} read in place from {root}. One view per collection; rows are read at the newest commit when queried.')}")
    for name, t in ts.items():
        cols = columns(t)
        fn = f"{s}.{ident('_mvs_' + name)}"
        sig = ", ".join(f"{ident(c)} {typ}" for c, typ, _, _ in cols)
        body = (f"import mvs.postgres\nreturn mvs.postgres.rows({root!r}, {ns_id!r}, {name!r})")
        out.append(f"CREATE OR REPLACE FUNCTION {fn}() RETURNS TABLE ({sig}) LANGUAGE plpython3u STABLE AS {literal(body)}")
        out.append(f"CREATE OR REPLACE VIEW {s}.{ident(name)} AS SELECT * FROM {fn}()")
        out.append(f"COMMENT ON VIEW {s}.{ident(name)} IS "
                   f"{literal(f'Collection {name} of MVS namespace {ns_id}: {t.num_rows} documents at commit {head}, one row per document.')}")
        for c, _, _, d in cols:
            out.append(f"COMMENT ON COLUMN {s}.{ident(name)}.{ident(c)} IS {literal(d)}")
    return out


INSTALL = [
    "CREATE SCHEMA IF NOT EXISTS mvs",
    "COMMENT ON SCHEMA mvs IS 'MVS in place: mvs.attach(root, namespace, schema) makes one view per collection; mvs.columns describes every attached column.'",
    """CREATE OR REPLACE FUNCTION mvs.attach(root text, namespace text DEFAULT NULL, schema_name text DEFAULT NULL)
RETURNS SETOF text LANGUAGE plpython3u AS $f$
import mvs.postgres
for st in mvs.postgres.ddl(root, namespace, schema_name):
    plpy.execute(st)
    yield st.split(" AS ")[0][:200]
$f$""",
    """CREATE OR REPLACE VIEW mvs.columns AS
SELECT n.nspname AS table_schema, c.relname AS table_name, a.attname AS column_name,
       format_type(a.atttypid, a.atttypmod) AS data_type,
       obj_description(c.oid, 'pg_class') AS table_description,
       col_description(c.oid, a.attnum) AS column_description
FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
JOIN pg_attribute a ON a.attrelid = c.oid AND a.attnum > 0 AND NOT a.attisdropped
WHERE c.relkind = 'v' AND obj_description(n.oid, 'pg_namespace') LIKE 'MVS namespace %'
ORDER BY 1, 2, a.attnum""",
    "COMMENT ON VIEW mvs.columns IS 'Every column of every attached MVS collection, with its type and description.'",
    """CREATE OR REPLACE FUNCTION mvs.namespaces(root text) RETURNS text[] LANGUAGE plpython3u AS $f$
import mvs
return mvs.open(root).namespaces()
$f$""",
    """CREATE OR REPLACE FUNCTION mvs.grant_reader(role_name text) RETURNS void LANGUAGE plpython3u AS $f$
q = plpy.quote_ident(role_name)
plpy.execute(f"GRANT USAGE ON SCHEMA mvs TO {q}")
plpy.execute(f"GRANT SELECT ON mvs.columns TO {q}")
for r in plpy.execute(\"SELECT nspname FROM pg_namespace WHERE obj_description(oid, 'pg_namespace') LIKE 'MVS namespace %'\"):
    s = plpy.quote_ident(r["nspname"])
    plpy.execute(f"GRANT USAGE ON SCHEMA {s} TO {q}")
    plpy.execute(f"GRANT SELECT ON ALL TABLES IN SCHEMA {s} TO {q}")
plpy.execute(f"ALTER ROLE {q} SET default_transaction_read_only = on")
$f$""",
    # attach and namespaces take a path or URL: only the owner may call them, so a reader cannot make the server read
    # anything other than the namespaces already attached.
    "REVOKE EXECUTE ON FUNCTION mvs.attach(text, text, text) FROM PUBLIC",
    "REVOKE EXECUTE ON FUNCTION mvs.namespaces(text) FROM PUBLIC",
    "REVOKE EXECUTE ON FUNCTION mvs.grant_reader(text) FROM PUBLIC",
]


def install(plpy) -> None:
    """Create the mvs schema, mvs.attach and mvs.columns in the current database (run inside PL/Python)."""
    for st in INSTALL:
        plpy.execute(st)


def script(root, namespace: str | None = None, schema: str | None = None) -> str:
    """The whole setup as one SQL script, for `psql -f`."""
    head = ["CREATE EXTENSION IF NOT EXISTS plpython3u", "CREATE EXTENSION IF NOT EXISTS vector"]
    return ";\n".join(head + INSTALL + ddl(root, namespace, schema)) + ";\n"
