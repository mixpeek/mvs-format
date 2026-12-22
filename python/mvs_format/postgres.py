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
    DO $$ import mvs_format.postgres; mvs_format.postgres.install(plpy) $$ LANGUAGE plpython3u;   -- the mvs schema and mvs.attach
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
from .table import is_json, tables as _tables

# Reads per (root, namespace): the Arrow tables at one commit, and when the head was last checked.
_CACHE: dict = {}
REFRESH = 1.0  # seconds between head checks; a query inside the window answers from the commit already read


def ident(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def literal(s: str) -> str:
    return "'" + str(s).replace("'", "''") + "'"


def pg_type(t: pa.DataType, meta: dict | None = None) -> str:
    meta = meta or {}
    if is_json(meta):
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
    json_text = is_json(f.metadata)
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
        body = (f"import mvs_format.postgres\nreturn mvs_format.postgres.rows({root!r}, {ns_id!r}, {name!r})")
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
import mvs_format.postgres
for st in mvs_format.postgres.ddl(root, namespace, schema_name):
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
import mvs_format
return mvs_format.open(root).namespaces()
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
    """CREATE OR REPLACE FUNCTION mvs.attach_mixpeek(api text, namespace text, schema_name text DEFAULT NULL)
RETURNS SETOF text LANGUAGE plpython3u AS $f$
import mvs_format.postgres
for st in mvs_format.postgres.mixpeek_ddl(api, namespace, schema_name):
    plpy.execute(st)
    yield st.split(" AS ")[0][:200]
$f$""",
    "REVOKE EXECUTE ON FUNCTION mvs.attach_mixpeek(text, text, text) FROM PUBLIC",
    # attach and namespaces take a path or URL: only the owner may call them, so a reader cannot make the server read
    # anything other than the namespaces already attached.
    "REVOKE EXECUTE ON FUNCTION mvs.attach(text, text, text) FROM PUBLIC",
    "REVOKE EXECUTE ON FUNCTION mvs.namespaces(text) FROM PUBLIC",
    "REVOKE EXECUTE ON FUNCTION mvs.grant_reader(text) FROM PUBLIC",
]


# --- a Mixpeek namespace, through its SQL endpoint ------------------------------------------------------------
#
# Mixpeek keeps every namespace in MVS. Its API answers `POST /v1/namespaces/{id}/sql` with the rows the caller's key
# may read, so a view here asks the API instead of reading objects: Mixpeek applies the key's collection scope and
# each document's access list, and nothing is kept in Postgres. The key comes from MIXPEEK_API_KEY in the server's
# environment and never appears in SQL.

MIXPEEK_ROWS = 10_000  # the endpoint's most rows per statement; a table with more is refused, never cut short

_DUCK_TO_PG = {"VARCHAR": "text", "BIGINT": "bigint", "INTEGER": "bigint", "SMALLINT": "bigint", "TINYINT": "bigint",
               "HUGEINT": "numeric", "UBIGINT": "numeric", "DOUBLE": "double precision", "FLOAT": "double precision",
               "BOOLEAN": "boolean", "DATE": "date", "TIMESTAMP": "timestamp", "TIMESTAMP WITH TIME ZONE": "timestamptz",
               "DECIMAL": "numeric"}


def _mixpeek_sql(api: str, namespace: str, query: str) -> dict:
    import os
    import urllib.request

    key = os.environ.get("MIXPEEK_API_KEY")
    if not key:
        raise RuntimeError("MIXPEEK_API_KEY is not set in the Postgres server's environment")
    req = urllib.request.Request(
        f"{api.rstrip('/')}/v1/namespaces/{namespace}/sql", method="POST",
        data=json.dumps({"query": query, "max_rows": MIXPEEK_ROWS}).encode(),
        headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.loads(r.read())
    except urllib.error.HTTPError as e:
        raise RuntimeError(f"Mixpeek answered {e.code}: {e.read()[:500].decode(errors='replace')}") from None


def mixpeek_rows(api: str, namespace: str, table: str, columns: list[tuple[str, str]]):
    """A Mixpeek collection's rows, for its view's function."""
    r = _mixpeek_sql(api, namespace, f"SELECT * FROM {ident(table)}")
    if r.get("truncated"):
        raise RuntimeError(f"{table} has more than {MIXPEEK_ROWS:,} rows; query it through the endpoint with a filter")
    names = [c["name"] for c in r["columns"]]
    out = []
    for row in r["rows"]:
        d = dict(zip(names, row))
        out.append({c: (json.dumps(d.get(c)) if t == "jsonb" and d.get(c) is not None and not isinstance(d.get(c), str)
                        else d.get(c)) for c, t in columns})
    return out


def mixpeek_ddl(api: str, namespace: str, schema: str | None = None) -> list[str]:
    """One view per collection the key can read, over a function that asks Mixpeek's SQL endpoint."""
    cols = _mixpeek_sql(api, namespace, "SELECT table_name, column_name, data_type, description FROM sql_columns")["rows"]
    tabs = dict(_mixpeek_sql(api, namespace, "SELECT table_name, description FROM sql_tables")["rows"])
    s = ident(schema or namespace)
    out = [f"CREATE SCHEMA IF NOT EXISTS {s}",
           f"COMMENT ON SCHEMA {s} IS {literal(f'MVS namespace {namespace} in Mixpeek ({api}), read through its SQL endpoint with the server key. One view per collection.')}"]
    by: dict[str, list] = {}
    for t, c, typ, d in cols:
        by.setdefault(t, []).append((c, _DUCK_TO_PG.get(typ.split("(")[0], "jsonb"), d))
    for t, cs in by.items():
        fn = f"{s}.{ident('_mvs_' + t)}"
        sig = ", ".join(f"{ident(c)} {typ}" for c, typ, _ in cs)
        body = (f"import mvs_format.postgres\nreturn mvs_format.postgres.mixpeek_rows({api!r}, {namespace!r}, {t!r}, "
                f"{[(c, typ) for c, typ, _ in cs]!r})")
        out.append(f"CREATE OR REPLACE FUNCTION {fn}() RETURNS TABLE ({sig}) LANGUAGE plpython3u VOLATILE AS {literal(body)}")
        out.append(f"CREATE OR REPLACE VIEW {s}.{ident(t)} AS SELECT * FROM {fn}()")
        out.append(f"COMMENT ON VIEW {s}.{ident(t)} IS {literal(tabs.get(t) or t)}")
        for c, _, d in cs:
            if d:
                out.append(f"COMMENT ON COLUMN {s}.{ident(t)}.{ident(c)} IS {literal(d)}")
    return out


def install(plpy) -> None:
    """Create the mvs schema, mvs.attach and mvs.columns in the current database (run inside PL/Python)."""
    for st in INSTALL:
        plpy.execute(st)


def script(root, namespace: str | None = None, schema: str | None = None) -> str:
    """The whole setup as one SQL script, for `psql -f`."""
    head = ["CREATE EXTENSION IF NOT EXISTS plpython3u", "CREATE EXTENSION IF NOT EXISTS vector"]
    return ";\n".join(head + INSTALL + ddl(root, namespace, schema)) + ";\n"
