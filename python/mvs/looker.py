"""Looker over MVS namespaces.

Looker has no DuckDB dialect. It reaches DuckDB through the Postgres wire protocol with its PostgreSQL 9.5+ dialect,
the route MotherDuck documents for its own service. This module gives Looker both halves:

    files = mvs.lookml("gs://bucket/mvs", connection="mvs")    # {path: LookML}: a view per collection and a model
    server = mvs.serve("gs://bucket/mvs", port=5433)           # a Postgres-wire endpoint over mvs.duckdb(...)
    server.serve_forever()

or from the shell:

    python -m mvs lookml ROOT --out ./lookml --connection mvs
    python -m mvs serve ROOT --port 5433 [--password-env MVS_PG_PASSWORD] [--refresh 60]

In Looker: Admin > Connections, dialect "PostgreSQL 9.5+", the host and port of `serve`, database `mvs`, and any user
name. Then add the generated files to a LookML project.

The endpoint is read only. Its tables are Arrow tables in this process; once they are built, DuckDB's access to files
and the network is switched off and its configuration locked, so no query can read or write anything else on the host,
and statements other than SELECT, EXPLAIN, SET and transaction control are refused, so no client can
change the views the others see. It listens on 127.0.0.1 unless given a password.
It answers from the commit it read at start, or from the newest commit when `refresh` is set (checked at most every
`refresh` seconds, before a query runs). The views live in a schema named after the namespace, the schema the
generated LookML names. They are also in `main`, the search path, so `FROM docs` works.
"""

from __future__ import annotations

import hmac
import keyword
import re
import threading
import time
from datetime import datetime

import pyarrow as pa

from .connectors import _need, views as _views
from .namespace import open as open_plane
from .table import tables as _tables

# Looker's PostgreSQL dialect writes its timeframes with TO_CHAR, which DuckDB lacks. A query that uses it is
# transpiled from Postgres to DuckDB (sqlglot, which maps TO_CHAR to STRFTIME); sqlglot misreads the fill-mode names,
# so those two formats are put right after it.
_FILL_MODE = {"'FM%uay'": "'%A'", "'F%month'": "'%B'"}


def pg_to_duckdb(sql: str) -> str:
    if "to_char" not in sql.lower():
        return sql
    import sqlglot

    out = ";\n".join(sqlglot.transpile(sql, read="postgres", write="duckdb"))
    for k, v in _FILL_MODE.items():
        out = out.replace(k, v)
    return out


# The statement types a read-only endpoint runs. SET is safe because the configuration is locked.
# SQL-level PREPARE and EXECUTE are left out (a prepared statement would be checked only when prepared); clients'
# prepared statements are the protocol's Parse and Bind, which reach here as the statement itself.
READ_STATEMENTS = {"SELECT", "EXPLAIN", "SET", "VARIABLE_SET", "TRANSACTION"}

_TIMEFRAMES_TS = ["raw", "time", "date", "week", "month", "quarter", "year"]
_TIMEFRAMES_DATE = ["raw", "date", "week", "month", "quarter", "year"]


def _ident(name: str, taken: set) -> str:
    """A LookML name: lower case letters, digits and underscores, not starting with a digit, unique in its scope."""
    s = re.sub(r"[^a-z0-9_]+", "_", name.lower()).strip("_") or "field"
    if s[0].isdigit() or keyword.iskeyword(s):
        s = "f_" + s
    base, n = s, 2
    while s in taken:
        s, n = f"{base}_{n}", n + 1
    taken.add(s)
    return s


def _q(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def _lstr(s: str) -> str:
    return '"' + s.replace("\\", "\\\\").replace('"', '\\"') + '"'


def _iso(col: pa.ChunkedArray) -> bool:
    """Every value is an ISO-8601 timestamp string (Mixpeek writes created_at and updated_at this way)."""
    vals = [v for v in col.to_pylist() if v is not None]
    if not vals:
        return False
    try:
        for v in vals:
            if len(v) < 10 or v[4] != "-":
                return False
            datetime.fromisoformat(v.replace("Z", "+00:00"))
        return True
    except (ValueError, TypeError, IndexError):
        return False


def _fields(path: list[str], t: pa.DataType, col, json_text: bool, taken: set, out: list) -> None:
    """LookML fields for one column (or one struct member), appended to out as (kind, name, attrs)."""
    sql = "${TABLE}." + ".".join(_q(p) for p in path)
    label = ".".join(path)
    group = path[0] if len(path) > 1 else None
    if pa.types.is_struct(t):
        for i in range(t.num_fields):
            f = t.field(i)
            sub = col.combine_chunks().field(i) if col is not None else None
            _fields(path + [f.name], f.type, pa.chunked_array([sub]) if sub is not None else None, False, taken, out)
        return
    name = _ident("__".join(path), taken)
    attrs = {"label": label} if group else {}
    if group:
        attrs["group_label"] = group
    if pa.types.is_timestamp(t) or pa.types.is_date(t) or (pa.types.is_string(t) and col is not None and _iso(col)):
        if pa.types.is_string(t):
            sql = f"CAST({sql} AS TIMESTAMPTZ)"
        frames = _TIMEFRAMES_DATE if pa.types.is_date(t) else _TIMEFRAMES_TS
        out.append(("dimension_group", name, {**attrs, "type": "time", "timeframes": frames,
                                              **({"datatype": "date"} if pa.types.is_date(t) else {}), "sql": sql}))
        return
    if pa.types.is_boolean(t):
        out.append(("dimension", name, {**attrs, "type": "yesno", "sql": sql}))
    elif pa.types.is_integer(t) or pa.types.is_floating(t) or pa.types.is_decimal(t):
        out.append(("dimension", name, {**attrs, "type": "number", "sql": sql}))
    elif pa.types.is_list(t) or pa.types.is_large_list(t) or pa.types.is_fixed_size_list(t):
        vt = t.value_type
        if pa.types.is_floating(vt) and pa.types.is_fixed_size_list(t):
            return  # a vector: nothing a BI tool can show
        if pa.types.is_string(vt) or pa.types.is_integer(vt) or pa.types.is_floating(vt) or pa.types.is_boolean(vt):
            out.append(("dimension", name, {**attrs, "type": "string", "sql": f"array_to_string({sql}, ', ')",
                                            "description": "The list's values, comma separated."}))
        else:  # a list of objects or lists: JSON text
            out.append(("dimension", name, {**attrs, "type": "string", "sql": f"CAST(to_json({sql}) AS VARCHAR)",
                                            "description": "JSON text."}))
    else:
        if json_text:
            attrs["description"] = "JSON text."
        out.append(("dimension", name, {**attrs, "type": "string", "sql": sql}))


def _render(kind: str, name: str, attrs: dict) -> str:
    lines = [f"  {kind}: {name} {{"]
    for k, v in attrs.items():
        if k == "sql":
            lines.append(f"    sql: {v} ;;")
        elif isinstance(v, list):
            lines.append(f"    {k}: [{', '.join(v)}]")
        elif isinstance(v, bool):
            lines.append(f"    {k}: {'yes' if v else 'no'}")
        elif k in ("type", "datatype"):
            lines.append(f"    {k}: {v}")
        else:
            lines.append(f"    {k}: {_lstr(str(v))}")
    lines.append("  }")
    return "\n".join(lines)


def view(name: str, t: pa.Table, schema: str) -> tuple[str, str]:
    """(view name, LookML text) for one collection's Arrow table."""
    vname = _ident(name, set())
    taken: set = {"count"}
    out: list = []
    for i, f in enumerate(t.schema):
        if f.name == "_vectors":
            continue
        json_text = (f.metadata or {}).get(b"mvs.encoding") == b"json"
        _fields([f.name], f.type, t.column(i), json_text, taken, out)
    for kind, fname, attrs in out:
        if fname == "document_id":
            attrs["primary_key"] = True
    out.append(("measure", "count", {"type": "count", "drill_fields": ["document_id"]}))
    body = "\n\n".join(_render(*o) for o in out)
    text = f"view: {vname} {{\n  sql_table_name: {_q(schema)}.{_q(name)} ;;\n\n{body}\n}}\n"
    return vname, text


def lookml(root, namespace: str | None = None, connection: str = "mvs", model: str | None = None,
           **kw) -> dict[str, str]:
    """{relative path: LookML}: views/<collection>.view.lkml for each collection and <model>.model.lkml with an
    explore per view. `kw` goes to mvs.tables (names=, schemas=, include_system=, at=)."""
    kw.pop("vectors", None)
    ns = open_plane(root).namespace(namespace)
    ts = _tables(ns, **kw)
    files, names = {}, []
    for name, t in ts.items():
        vname, text = view(name, t, ns.id)
        files[f"views/{vname}.view.lkml"] = text
        names.append(vname)
    m = model or _ident(ns.id, set())
    explores = "\n".join(f"explore: {n} {{}}" for n in names)
    files[f"{m}.model.lkml"] = f'connection: {_lstr(connection)}\n\ninclude: "/views/*.view.lkml"\n\n{explores}\n'
    return files


class _Cursor:
    """DuckDB 2.0 dropped fetch_record_batch, which buenavista 0.5 calls; to_arrow_reader replaces it (1.x has the
    old name). A column of DuckDB's NULL type (pgjdbc's catalog queries select bare NULLs) has no Postgres type, so
    it goes out as text."""

    def __init__(self, cur):
        self._cur = cur

    def fetch_record_batch(self, *a):
        import warnings

        with warnings.catch_warnings():
            warnings.simplefilter("ignore")  # the copy it warns of is one result set, already bounded by the query
            r = self._cur.to_arrow_reader(*a) if hasattr(self._cur, "to_arrow_reader") else self._cur.fetch_record_batch(*a)
        if not any(pa.types.is_null(f.type) for f in r.schema):
            return r
        schema = pa.schema([pa.field(f.name, pa.utf8()) if pa.types.is_null(f.type) else f for f in r.schema])
        return pa.RecordBatchReader.from_batches(schema, (b.cast(schema) for b in r))

    def __getattr__(self, k):
        return getattr(self._cur, k)


class Endpoint:
    """The tables a Postgres-wire endpoint answers from, swapped whole when the namespace moves."""

    def __init__(self, root, namespace=None, refresh: float | None = None, **kw):
        self.root, self.namespace, self.refresh, self.kw = root, namespace, refresh, kw
        self.lock = threading.Lock()
        ddb = _need("duckdb", "duckdb")
        self.db = ddb.connect()
        self.version = 0
        kw.pop("vectors", None)  # Looker has no use for vectors; their columns stay out
        self._load()
        self.db.execute("SET GLOBAL TimeZone = 'UTC'")  # Looker's timeframes read in the connection's zone; MVS writes UTC
        self.db.execute("SET enable_external_access = false")
        self.db.execute("SET lock_configuration = true")
        self.checked = time.monotonic()

    def _read(self):
        ns = open_plane(self.root).namespace(self.namespace)
        head = ns.head()
        return ns.id, head, _tables(ns, at=head, **self.kw)

    def _load(self):
        self.ns_id, self.head, self.tables = self._read()
        _views(self.db, self.ns_id, self.tables)
        self.version += 1

    def maybe_refresh(self):
        if not self.refresh or time.monotonic() - self.checked < self.refresh:
            return
        with self.lock:
            if time.monotonic() - self.checked < self.refresh:
                return
            self.checked = time.monotonic()
            if open_plane(self.root).namespace(self.namespace).head() == self.head:
                return
            _, head, ts = self._read()
            # a new collection, or one whose columns changed, needs its views (re)made; DDL runs with access off
            changed = {n: t for n, t in ts.items() if n not in self.tables or not t.schema.equals(self.tables[n].schema)}
            if changed:
                _views(self.db, self.ns_id, changed)
            self.head, self.tables = head, ts
            self.version += 1

    def check(self, cur, sql: str) -> None:
        """Refuse any statement that could change the catalog the sessions share (DROP VIEW, CREATE TABLE, ...)."""
        try:
            kinds = [st.type.name for st in cur.extract_statements(sql)] if sql.strip() else []
        except Exception:
            return  # DuckDB reports its own parse error when the statement runs
        bad = [k for k in kinds if k not in READ_STATEMENTS]
        if bad:
            raise PermissionError(f"this endpoint is read only; refused a {bad[0]} statement")

    def bind(self, cur, have: int) -> int:
        """Register the current tables on a session's cursor (registrations are per connection in DuckDB)."""
        if have != self.version:
            for name, t in self.tables.items():
                cur.register(f"__mvs_{name}", t)
        return self.version


def serve(root, namespace: str | None = None, host: str = "127.0.0.1", port: int = 5433,
          password: str | None = None, refresh: float | None = None, **kw):
    """A Postgres-wire server (buenavista) over the namespace's collections. Call serve_forever() on it.

    With `password`, clients authenticate with it (MD5) under any user name. `kw` goes to mvs.tables."""
    if not password and host not in ("127.0.0.1", "localhost", "::1"):
        raise ValueError(f"serve on {host} needs a password; without one it listens on 127.0.0.1 only")
    _need("buenavista", "looker")
    from buenavista import bv_dialects, postgres, rewrite
    from buenavista.backends.duckdb import DuckDBConnection, DuckDBSession

    ep = Endpoint(root, namespace, refresh=refresh, **kw)

    class Rewriter(rewrite.Rewriter):
        def rewrite(self, sql: str) -> str:
            if sql.strip().lower().rstrip(";") in ("select pg_catalog.version()", "select version()"):
                return "SELECT 'PostgreSQL 14.0 (MVS over DuckDB)' AS version"
            return super().rewrite(pg_to_duckdb(sql))

    class Session(DuckDBSession):
        def __init__(self, cursor):
            self._have = 0
            super().__init__(_Cursor(cursor))

        def execute_sql(self, sql: str, params=None):
            ep.check(self._cursor, sql)
            ep.maybe_refresh()
            self._have = ep.bind(self._cursor, self._have)
            return super().execute_sql(sql, params)

    class Conn(DuckDBConnection):
        def parameters(self):
            return {"server_version": "14.0", "client_encoding": "UTF8", "DateStyle": "ISO",
                    "standard_conforming_strings": "on", "integer_datetimes": "on", "TimeZone": "UTC"}

        def new_session(self):
            cur = self.db.cursor()
            cur.execute("SET search_path = 'main'")
            return Session(cur)

    class _Any(dict):
        """MD5 auth with one password for every user name."""

        def __contains__(self, user):
            return True

        def __getitem__(self, user):
            return password

        def get(self, user, default=None):
            return password

    class Handler(postgres.BuenaVistaHandler):
        def handle_md5_password(self, ctx, payload):
            if hmac.compare_digest(payload.decode("utf-8").rstrip("\x00"), ctx.get_hashed_password(self.server.auth)):
                self.send_authentication_ok()
                self.handle_post_auth(ctx)
            else:
                self.send_error("Invalid password")

    class Server(postgres.BuenaVistaServer):
        def __init__(self, *a, **k):
            super().__init__(*a, **k)
            self.RequestHandlerClass = Handler

        def verify_request(self, request, client_address) -> bool:
            return True  # the bind address and the password decide who reaches it

    auth = _Any() if password else None
    server = Server((host, port), Conn(ep.db), rewriter=Rewriter(bv_dialects.BVPostgres(), bv_dialects.BVDuckDB()),
                    auth=auth)
    server.endpoint = ep
    return server
