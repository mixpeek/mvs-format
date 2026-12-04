"""Looker's path to an MVS namespace, end to end: the LookML `mvs.lookml` generates, and `mvs.serve` answering the SQL
Looker's PostgreSQL 9.5+ dialect writes for every field of it, through two Postgres clients.

    python lifecycle/looker.py --store ROOT [--namespace ID] [--jdbc postgresql.jar] [--out lookml/]

1. Every generated file parses as LookML (lkml), there is a view per collection, and every column but the vectors is
   a field of its view (a struct's members each a field).
2. For each field, the query Looker sends when you pick that field and Count in an explore runs through the endpoint:
   psycopg, and pgjdbc (Looker's own driver) when `--jdbc` names its jar. Each answer must equal the same grouping
   computed in Python from the Arrow table the endpoint serves, with no DuckDB in the comparison. Time fields are
   checked for every timeframe the view offers.
3. pgjdbc's DatabaseMetaData lists every view with its columns, which is what Looker's schema browser reads. A
   struct or list column is the exception: pgjdbc joins pg_type, which has no row for either, so the browser omits
   it, and Looker reaches it through the generated fields instead.
4. The endpoint refuses a wrong password, a statement that would change the catalog, and file access.

It writes nothing to the store. Exit 0 when every check holds, 1 when one fails, 2 when a step could not run.
"""

from __future__ import annotations

import argparse
import datetime as dt
import json
import os
import re
import secrets
import subprocess
import sys
import tempfile
import threading
import time
from collections import Counter
from pathlib import Path

import lkml
import psycopg
import pyarrow as pa

import mvs

HERE = Path(__file__).resolve().parent

# The SQL Looker's PostgreSQL dialect writes for each timeframe of a dimension_group, around the field's sql.
TIMEFRAME_SQL = {
    "time": "TO_CHAR(DATE_TRUNC('second', {x}), 'YYYY-MM-DD HH24:MI:SS')",
    "date": "DATE({x})",
    "week": "TO_CHAR(DATE_TRUNC('week', {x}), 'YYYY-MM-DD')",
    "month": "TO_CHAR(DATE_TRUNC('month', {x}), 'YYYY-MM')",
    "quarter": "TO_CHAR(DATE_TRUNC('month', CAST(DATE_TRUNC('quarter', {x}) AS DATE)), 'YYYY-MM')",
    "year": "EXTRACT(YEAR FROM {x})::integer",
}


def _ts(v):
    if v is None:
        return None
    if isinstance(v, str):
        v = dt.datetime.fromisoformat(v.replace("Z", "+00:00"))
    if isinstance(v, dt.datetime):
        return v.astimezone(dt.timezone.utc) if v.tzinfo else v
    return v  # a date


def timeframe(v, frame: str):
    """What Postgres answers for one timeframe of one value, computed in Python."""
    v = _ts(v)
    if v is None:
        return None
    d = v.date() if isinstance(v, dt.datetime) else v
    if frame == "time":
        return v.strftime("%Y-%m-%d %H:%M:%S") if isinstance(v, dt.datetime) else d.strftime("%Y-%m-%d 00:00:00")
    if frame == "date":
        return d.isoformat()
    if frame == "week":
        return (d - dt.timedelta(days=d.weekday())).isoformat()
    if frame == "month":
        return d.strftime("%Y-%m")
    if frame == "quarter":
        return f"{d.year}-{(d.month - 1) // 3 * 3 + 1:02d}"
    if frame == "year":
        return str(d.year)
    raise KeyError(frame)


def norm(v):
    """One spelling for a value whichever client returned it."""
    if v is None:
        return None
    if isinstance(v, bool):
        return "true" if v else "false"
    if isinstance(v, (dt.date, dt.datetime)):
        return v.isoformat()
    if isinstance(v, (int, float)):
        return repr(float(v))
    s = str(v)
    try:
        if s.strip() and s.lstrip("-").replace(".", "", 1).replace("e", "", 1).replace("E", "", 1).replace("+", "").isdigit():
            return repr(float(s))
    except ValueError:
        pass
    return s


def unescape(s: str):
    """Undo LookerJdbc.java's clean(): \\N is SQL NULL, and \\\\, \\t and \\n are put back."""
    if s == "\\N":
        return None
    return re.sub(r"\\(.)", lambda m: {"t": "\t", "n": "\n"}.get(m.group(1), m.group(1)), s)


def _path(row: dict, sql: str):
    """The value at ${TABLE}."a"."b" in a row of the Arrow table."""
    parts = [p.strip('"').replace('""', '"') for p in sql.replace("${TABLE}.", "", 1).split('"."')]
    v = row
    for p in parts:
        if not isinstance(v, dict):
            return None
        v = v.get(p)
    return v


def fields(view: dict):
    """(field name, Looker SQL with ${TABLE} as the view's alias, python value from a row) for every selectable field."""
    name = view["name"]
    for d in view.get("dimensions", []):
        sql, typ = d["sql"].strip(), d.get("type", "string")
        expr = sql.replace("${TABLE}", name)
        if typ == "yesno":
            yield d["name"], f"CASE WHEN {expr} THEN 'Yes' ELSE 'No' END", lambda r, s=sql: "Yes" if _path(r, s) else "No"
        elif sql.startswith("array_to_string("):
            inner = sql[len("array_to_string("):sql.rindex(", ', ')")]
            yield d["name"], expr, lambda r, s=inner: None if _path(r, s) is None else ", ".join(
                str(x) for x in _path(r, s) if x is not None)
        elif sql.startswith("CAST(to_json("):
            inner = sql[len("CAST(to_json("):-len(") AS VARCHAR)")]
            yield d["name"], expr, lambda r, s=inner: None if _path(r, s) is None else json.dumps(
                _path(r, s), separators=(",", ":"), ensure_ascii=False, default=str)
        else:
            yield d["name"], expr, lambda r, s=sql: _path(r, s)
    for g in view.get("dimension_groups", []):
        sql = g["sql"].strip()
        raw = sql[len("CAST("):-len(" AS TIMESTAMPTZ)")] if sql.startswith("CAST(") else sql
        for frame in g.get("timeframes", []):
            if frame == "raw":
                continue
            expr = TIMEFRAME_SQL[frame].format(x=sql.replace("${TABLE}", name))
            yield f"{g['name']}_{frame}", expr, lambda r, s=raw, f=frame: timeframe(_path(r, s), f)


def main(argv=None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("--store", required=True)
    ap.add_argument("--namespace")
    ap.add_argument("--jdbc", help="path to the PostgreSQL JDBC jar; the pgjdbc leg runs when given")
    ap.add_argument("--out", help="write the generated LookML here")
    a = ap.parse_args(argv)
    fails: list[str] = []
    summary: dict = {}

    t0 = time.monotonic()
    password = secrets.token_urlsafe(16)
    srv = mvs.serve(a.store, a.namespace, port=0, password=password)
    port = srv.server_address[1]
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    ep = srv.endpoint
    summary["serve_open_s"] = round(time.monotonic() - t0, 2)
    summary["namespace"], summary["commit"] = ep.ns_id, ep.head

    # 1. LookML at the commit the endpoint serves
    files = mvs.lookml(a.store, ep.ns_id, at=ep.head)
    if a.out:
        for p, text in files.items():
            Path(a.out, p).parent.mkdir(parents=True, exist_ok=True)
            Path(a.out, p).write_text(text)
    views = {}
    for p, text in files.items():
        try:
            parsed = lkml.load(text)
        except Exception as e:
            fails.append(f"{p} does not parse as LookML: {e}")
            continue
        for v in parsed.get("views", []):
            views[v["name"]] = v
    model = next(p for p in files if p.endswith(".model.lkml"))
    explores = [e["name"] for e in lkml.load(files[model]).get("explores", [])]
    summary["views"], summary["explores"] = len(views), len(explores)
    if set(explores) != set(views):
        fails.append(f"explores {sorted(explores)} are not the views {sorted(views)}")
    by_table = {}
    for vname, v in views.items():
        table = v["sql_table_name"].split(".")[-1].strip().strip('"')
        by_table[table] = vname
    if set(by_table) != set(ep.tables):
        fails.append(f"views name the tables {sorted(by_table)}; the namespace holds {sorted(ep.tables)}")

    # 2. every field through the endpoint, against Python's grouping of the Arrow table
    queries, expected = [], {}
    nfields = 0
    for table, t in ep.tables.items():
        vname = by_table.get(table)
        if vname is None:
            continue
        v = views[vname]
        rows = t.to_pylist()
        covered = {d["sql"].split('"')[1] for d in v.get("dimensions", []) + v.get("dimension_groups", [])}
        missing = [f.name for f in t.schema if f.name != "_vectors" and f.name not in covered]
        if missing:
            fails.append(f"{vname}: no field for columns {missing}")
        frm = f'{v["sql_table_name"].strip()} AS {vname}'
        queries.append((f"{vname}.count", f"SELECT COUNT(*) AS \"{vname}.count\" FROM {frm}"))
        expected[f"{vname}.count"] = Counter({(norm(len(rows)),): 1})
        if rows:
            pk = rows[0]["document_id"].replace("'", "''")
            queries.append((f"{vname}.filter", f"SELECT {vname}.\"document_id\" AS \"{vname}.document_id\", COUNT(*) "
                            f"FROM {frm} WHERE ({vname}.\"document_id\") = '{pk}' GROUP BY 1"))
            expected[f"{vname}.filter"] = Counter({(norm(rows[0]["document_id"]), norm(1)): 1})
        for fname, expr, py in fields(v):
            nfields += 1
            qid = f"{vname}.{fname}"
            queries.append((qid, f'SELECT {expr} AS "{qid}", COUNT(*) AS "{vname}.count" FROM {frm} '
                                 f"GROUP BY 1 ORDER BY 2 DESC"))
            expected[qid] = Counter((norm(k), norm(n)) for k, n in Counter(py(r) for r in rows).items())
    summary["fields"], summary["queries"] = nfields, len(queries)

    url = f"host=127.0.0.1 port={port} user=looker dbname=mvs password={password}"
    agree = 0
    with psycopg.connect(url, autocommit=True) as c:
        for qid, sql in queries:
            try:
                got = Counter(tuple(norm(x) for x in r) for r in c.execute(sql).fetchall())
            except Exception as e:
                fails.append(f"psycopg {qid}: {e}")
                continue
            if got != expected[qid]:
                fails.append(f"psycopg {qid}: {sorted(got.items(), key=str)[:3]} != {sorted(expected[qid].items(), key=str)[:3]}")
            else:
                agree += 1
    summary["psycopg_queries_equal"] = f"{agree} of {len(queries)}"

    # 4. refusals
    try:
        psycopg.connect(url.replace(password, password + "x"), autocommit=True).close()
        fails.append("a wrong password was accepted")
    except psycopg.OperationalError:
        pass
    with psycopg.connect(url, autocommit=True) as c:
        first = next(iter(ep.tables), None)
        for sql in ([f'DROP VIEW "{first}"'] if first else []) + ["CREATE TABLE t AS SELECT 1",
                                                                   "SELECT * FROM read_csv('/etc/hosts')",
                                                                   "SET enable_external_access = true"]:
            try:
                c.execute(sql)
                fails.append(f"the endpoint ran {sql!r}")
            except psycopg.Error:
                pass
    summary["refusals"] = "wrong password, DROP VIEW, CREATE TABLE, read_csv, SET enable_external_access"

    # 2 and 3 through pgjdbc
    if a.jdbc:
        with tempfile.TemporaryDirectory() as d:
            qf = Path(d, "queries.tsv")
            qf.write_text("".join(f"{qid}\t{sql}\n" for qid, sql in queries))
            jurl = f"jdbc:postgresql://127.0.0.1:{port}/mvs?sslmode=disable"
            p = subprocess.run(["java", "-cp", a.jdbc, str(HERE / "LookerJdbc.java"), jurl, "looker", password, str(qf)],
                               capture_output=True, text=True, timeout=600)
        if p.returncode == 2 or not p.stdout:
            print(p.stdout[-2000:], p.stderr[-2000:], file=sys.stderr)
            fails.append("pgjdbc could not connect")
        else:
            got: dict = {}
            meta = set()
            for line in p.stdout.splitlines():
                kind, _, rest = line.partition("\t")
                parts = [unescape(x) for x in rest.split("\t")]
                if kind == "ROW":
                    got.setdefault(parts[0], Counter())[tuple(norm(x) for x in parts[1:])] += 1
                elif kind == "END":
                    got.setdefault(parts[0], Counter())
                elif kind == "META":
                    meta.add((parts[0], parts[1], parts[2]))
                elif kind == "ERR":
                    fails.append(f"pgjdbc {parts[0]}: {parts[1][:300] if len(parts) > 1 else ''}")
            jagree = sum(1 for qid in expected if got.get(qid) == expected[qid])
            for qid in expected:
                if qid in got and got[qid] != expected[qid]:
                    fails.append(f"pgjdbc {qid}: {sorted(got[qid].items(), key=str)[:3]} != {sorted(expected[qid].items(), key=str)[:3]}")
            summary["pgjdbc_queries_equal"] = f"{jagree} of {len(queries)}"
            for table, t in ep.tables.items():
                # pgjdbc's catalog query joins pg_type, which has no row for DuckDB's STRUCT or LIST, so those
                # columns are not listed; Looker reaches them through the view's fields, which the queries checked.
                cols = {f.name for f in t.schema if f.name != "_vectors" and not pa.types.is_nested(f.type)}
                seen = {c for s, tb, c in meta if s == ep.ns_id and tb == table}
                if not cols <= seen:
                    fails.append(f"pgjdbc metadata for {ep.ns_id}.{table} lacks {sorted(cols - seen)}")
            summary["pgjdbc_metadata_tables"] = len({(s, tb) for s, tb, _ in meta if s == ep.ns_id})
    srv.shutdown()
    summary["fails"] = fails[:20]
    summary["ok"] = not fails
    print(json.dumps(summary, indent=1, default=str))
    return 0 if not fails else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, KeyError, ImportError) as e:
        print(f"could not run: {e}", file=sys.stderr)
        sys.exit(2)
