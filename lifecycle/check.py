"""End to end: a namespace read live through the SQL connectors, exported to Parquet, and both checked against the
API that serves the same namespace.

    python lifecycle/check.py --store gs://bucket/mvs --namespace ns_x --api https://api.mixpeek.com   # Mixpeek
    python lifecycle/check.py --store ~/.minipeek/mvs --namespace ns_y --api http://127.0.0.1:8088      # minipeek

The API key, when the API needs one, is read from MIXPEEK_API_KEY. Storage credentials come from the environment the
fsspec driver reads (GOOGLE_APPLICATION_CREDENTIALS for gs://, AWS_* for s3://). Nothing is written to the store or
the API: the check reads both and writes Parquet under --out.

Steps, each counted in the JSON summary it prints:

1. Every collection's documents from the API (`/v1/collections/list`, `/v1/collections/{id}/documents/list` with
   vectors), read at the same time as step 2.
2. The namespace in DuckDB through `mvs.duckdb()`: every collection a view over the stored objects, one commit pinned.
3. Each DuckDB row against the API document with the same document_id: every stored value must be equal at the same
   path, and every vector must equal the API's vector (exactly, or after rounding to f16, the precision a compacted
   generation stores).
4. Each table exported with `COPY ... TO 'x.parquet'`, read back in a fresh DuckDB, and required to hold exactly the
   live rows (EXCEPT ALL both ways) and to pass step 3 against the API again.
5. Polars and pandas through `mvs.polars()` and `mvs.pandas()`: the same document ids per collection.

Exit 0 when every check holds, 1 when one fails, 2 when a step could not run.
"""

from __future__ import annotations

import argparse
import json
import os
import sys
import time
import urllib.error
import urllib.request
from pathlib import Path

import numpy as np

import mvs

# What the API adds when it answers a read, and what it hides; neither is a stored value to compare.
API_COMPUTED = {"vector_hydration_incomplete", "searchable_at", "_vectors", "score", "_score"}
API_HIDDEN = {"_mvs_namespace", "internal_id"}
# Stored on a document and left out of Mixpeek's document response (shared/collection/documents/models.py excludes the
# root lineage fields; the embedder record stays internal). minipeek returns Mixpeek's response shapes since 12-10.
DOCUMENT_UNSHOWN = {"root_object_id", "source_object_id"}
DOCUMENT_UNSHOWN_PREFIXES = ("_internal.embedder",)
VOLATILE = {"_internal.last_accessed_at"}
# A bucket object's row: its identity is the object id and the bucket's system collection, and the objects endpoint
# shows neither those columns nor these two stored paths.
# body (a schema field whose value lives in a blob), and _content_hash, are not returned by the objects endpoint.
OBJECT_UNSHOWN = {"document_id", "collection_id", "edges", "_internal.collection_id", "body", "_content_hash"}  # rewritten by reads, so it moves between any two snapshots


def api_documents(base: str, ns: str) -> tuple[dict, dict]:
    key = os.environ.get("MIXPEEK_API_KEY")
    h = {"Content-Type": "application/json", "X-Namespace": ns}
    if key:
        h["Authorization"] = f"Bearer {key}"

    def call(method, path, body=None):
        r = urllib.request.Request(base.rstrip("/") + path, method=method, headers=h,
                                   data=json.dumps(body).encode() if body is not None else None)
        try:
            with urllib.request.urlopen(r, timeout=120) as f:
                return json.load(f)
        except urllib.error.HTTPError as e:  # name the route, so a changed API reads as which one
            raise urllib.error.URLError(f"{method} {path}: HTTP {e.code} {e.read()[:300]!r}") from e

    cols = call("POST", "/v1/collections/list?include_system=true", {}).get("results", [])
    names = {c["collection_id"]: c.get("collection_name") for c in cols}
    docs = {}
    for c in cols:
        cursor = None
        while True:
            body = {"limit": 100, "return_vectors": True}
            if cursor:
                body["cursor"] = cursor
            r = call("POST", f"/v1/collections/{c['collection_id']}/documents/list", body)
            for d in r.get("results", []):
                docs[d["document_id"]] = d
            cursor = (r.get("pagination") or {}).get("next_cursor")
            if not cursor or not r.get("results"):
                break
    # A bucket's objects are the points of its system collection; the API serves them from the bucket.
    for b in call("POST", "/v1/buckets/list", {}).get("results", []):
        cursor = None
        while True:
            body = {"limit": 100}
            if cursor:
                body["cursor"] = cursor
            r = call("POST", f"/v1/buckets/{b['bucket_id']}/objects/list", body)
            for o in r.get("results", []):
                docs[o["object_id"]] = o
            cursor = (r.get("pagination") or {}).get("next_cursor")
            if not cursor or not r.get("results"):
                break
    return docs, names


def leaves(x, p=""):
    if isinstance(x, dict) and x:
        for k, v in x.items():
            yield from leaves(v, f"{p}.{k}" if p else k)
    else:
        yield p, x


def _instant(x):
    """An epoch number or an ISO 8601 string as an aware datetime, or None."""
    from datetime import datetime, timezone

    try:
        if isinstance(x, (int, float)) and not isinstance(x, bool):
            return datetime.fromtimestamp(x, timezone.utc)
        if isinstance(x, str) and len(x) >= 19 and x[4] == "-" and x[10] in "T ":
            d = datetime.fromisoformat(x.replace("Z", "+00:00"))
            return d if d.tzinfo else d.replace(tzinfo=timezone.utc)
    except (ValueError, OverflowError, OSError):
        return None
    return None


def _blobs(x):
    """A list of blobs as (blob_id, property, value): the store keeps the value under `data`, the API under
    `properties.value`."""
    if not (isinstance(x, list) and x and all(isinstance(b, dict) and "blob_id" in b for b in x)):
        return None
    return sorted((str(b.get("blob_id")), str(b.get("property")),
                   json.dumps(b["data"] if "data" in b else (b.get("properties") or {}).get("value"), sort_keys=True))
                  for b in x)


def same(stored, shown) -> bool:
    if stored == shown or json.dumps(stored, sort_keys=True) == json.dumps(shown, sort_keys=True):
        return True
    a, b = _instant(stored), _instant(shown)
    if a is not None and b is not None and not isinstance(stored, str):
        return abs((a - b).total_seconds()) < 1e-3  # the same instant, stored as epoch seconds, shown as ISO 8601
    sa, sb = _blobs(stored), _blobs(shown)
    return sa is not None and sa == sb


def row_payload(row: dict, vector_cols: set, json_cols: set) -> tuple[dict, dict]:
    """A SQL row back to (stored payload, vectors): the columns tagged as JSON text parsed, `_extra` values put back."""
    p, vecs = {}, {}
    for k, v in row.items():
        if k == "_vectors" or k == "_extra":
            continue
        if k in vector_cols:
            if v is not None:
                vecs[k] = np.asarray(v, np.float32)
            continue
        if isinstance(v, str) and k in json_cols:
            v = json.loads(v)
        p[k] = v
    for ptr, v in json.loads(row.get("_extra") or "{}").items():
        parts = [s.replace("~1", "/").replace("~0", "~") for s in ptr.lstrip("/").split("/")]
        d = p
        for s in parts[:-1]:
            d = d.setdefault(s, {})
        d[parts[-1]] = v
    return p, vecs


def compare(rows: list[dict], vector_cols: set, json_cols: set, api: dict, tally: dict) -> None:
    for row in rows:
        did = row["document_id"]
        a = api.get(did)
        if a is None:
            tally["rows_not_in_api"].append(did)
            continue
        tally["rows_matched"] += 1
        p, vecs = row_payload(row, vector_cols, json_cols)
        is_object = "object_id" in a and "document_id" not in a
        if is_object:
            tally["object_rows"] += 1
            if a["object_id"] != did:
                tally["values_differ"]["object_id"] = tally["values_differ"].get("object_id", 0) + 1
        A = dict(leaves({k: v for k, v in a.items() if k not in API_COMPUTED}))
        for path, v in leaves(p):
            if v is None or path in VOLATILE or path.split(".")[0] in API_HIDDEN:
                continue
            if is_object and (path in OBJECT_UNSHOWN or (path == "metadata" and v == {})):
                continue
            if not is_object and (path in DOCUMENT_UNSHOWN or path.startswith(DOCUMENT_UNSHOWN_PREFIXES)):
                continue
            tally["values"] += 1
            w = A.get(path, None)
            if path not in A:
                tally["values_not_in_api"][path] = tally["values_not_in_api"].get(path, 0) + 1
            elif same(v, w):
                tally["values_equal"] += 1
            else:
                tally["values_differ"][path] = tally["values_differ"].get(path, 0) + 1
        # Mixpeek returns each requested vector as a top-level field; minipeek returns them under `_vectors`.
        cands = list(a.values()) + (list(a["_vectors"].values()) if isinstance(a.get("_vectors"), dict) else [])
        apivecs = [np.asarray(x, np.float32) for x in cands
                   if isinstance(x, list) and len(x) > 8 and all(isinstance(e, (int, float)) for e in x[:8])]
        for name, v in vecs.items():
            tally["vectors"] += 1
            if any(w.shape == v.shape and (np.array_equal(v, w) or np.array_equal(v, w.astype(np.float16).astype(np.float32)))
                   for w in apivecs):
                tally["vectors_equal"] += 1
            else:
                tally["vectors_differ"].append(f"{did}:{name}")


def new_tally():
    return {"rows_matched": 0, "object_rows": 0, "rows_not_in_api": [], "values": 0, "values_equal": 0, "values_not_in_api": {},
            "values_differ": {}, "vectors": 0, "vectors_equal": 0, "vectors_differ": []}


def ok(t: dict) -> bool:
    return not (t["rows_not_in_api"] or t["values_not_in_api"] or t["values_differ"] or t["vectors_differ"])


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--store", required=True, help="the plane root holding ns/<id>/ (a directory, gs://, s3://)")
    ap.add_argument("--namespace", required=True)
    ap.add_argument("--api", required=True, help="the API serving the namespace (Mixpeek or minipeek)")
    ap.add_argument("--out", default="lifecycle-out", help="where the Parquet export goes")
    a = ap.parse_args(argv)
    import duckdb

    out = Path(a.out) / a.namespace
    out.mkdir(parents=True, exist_ok=True)
    s: dict = {"store": a.store, "namespace": a.namespace, "api": a.api}
    t0 = time.time()
    api, names = api_documents(a.api, a.namespace)
    s["api_documents"], s["api_collections"] = len(api), len(names)
    s["api_seconds"] = round(time.time() - t0, 1)

    t0 = time.time()
    con = mvs.duckdb(a.store, namespace=a.namespace, vectors=True, include_system=True)
    s["duckdb_open_seconds"] = round(time.time() - t0, 1)
    # Which utf8 columns hold JSON text: the Arrow field tag (mvs.encoding = json), which DuckDB views do not carry.
    tagged = {name: {f.name for f in t.schema if (f.metadata or {}).get(b"mvs.encoding") == b"json"}
              for name, t in mvs.tables(mvs.open(a.store).namespace(a.namespace), include_system=True).items()}
    tabs = [r[0] for r in con.sql("SELECT table_name FROM information_schema.tables "
                                  f"WHERE table_schema = '{a.namespace}' ORDER BY 1").fetchall()]
    s["sql_tables"] = len(tabs)
    live, exported = new_tally(), new_tally()
    s["tables"] = {}
    sql_ids: dict[str, set] = {}
    for t in tabs:
        rel = con.sql(f'SELECT * FROM "{a.namespace}"."{t}"')
        cols = rel.columns
        types = dict(zip(cols, [str(x) for x in rel.types]))
        vector_cols = {c for c, ty in types.items() if ty.startswith("FLOAT[")}
        rows = rel.arrow()
        rows = (rows.read_all() if hasattr(rows, "read_all") else rows).to_pylist()
        sql_ids[t] = {r["document_id"] for r in rows}
        compare(rows, vector_cols, tagged.get(t, set()), api, live)
        pq = out / f"{t}.parquet"
        # The dense vectors are columns of their own (FLOAT[dim]); the `_vectors` struct repeats them.
        sel = f'SELECT * {"EXCLUDE (_vectors) " if "_vectors" in cols else ""}FROM "{a.namespace}"."{t}"'
        con.execute(f"COPY ({sel}) TO '{pq}' (FORMAT parquet)")
        fresh = duckdb.connect()
        n_pq = fresh.sql(f"SELECT count(*) FROM read_parquet('{pq}')").fetchall()[0][0]
        lt = con.sql(sel).arrow()
        fresh.register("live_t", lt.read_all() if hasattr(lt, "read_all") else lt)
        a_minus_b = fresh.sql(f"SELECT count(*) FROM (SELECT * FROM live_t EXCEPT ALL SELECT * FROM read_parquet('{pq}'))").fetchall()[0][0]
        b_minus_a = fresh.sql(f"SELECT count(*) FROM (SELECT * FROM read_parquet('{pq}') EXCEPT ALL SELECT * FROM live_t)").fetchall()[0][0]
        prow = fresh.sql(f"SELECT * FROM read_parquet('{pq}')").arrow()
        prow = (prow.read_all() if hasattr(prow, "read_all") else prow).to_pylist()
        compare(prow, vector_cols, tagged.get(t, set()), api, exported)
        s["tables"][t] = {"name": names.get(t), "rows": len(rows), "parquet_rows": n_pq,
                          "parquet_bytes": pq.stat().st_size, "live_not_in_parquet": a_minus_b,
                          "parquet_not_in_live": b_minus_a, "vector_columns": sorted(vector_cols)}
    covered = set().union(*sql_ids.values()) if sql_ids else set()
    missing = sorted(set(api) - covered)
    # minipeek stores a bucket's objects as points of the namespace; Mixpeek keeps them in its own database, so the
    # store holds none of them. A missing document always fails; missing objects are counted.
    s["api_documents_not_in_sql"] = [m for m in missing if "document_id" in api[m]][:20]
    s["api_objects_not_in_store"] = len([m for m in missing if "document_id" not in api[m]])
    s["live_vs_api"], s["parquet_vs_api"] = live, exported

    engines = {}
    for eng in ("polars", "pandas"):
        try:
            for t in tabs:
                df = getattr(mvs, eng)(a.store, t, namespace=a.namespace, include_system=True)
                if eng == "polars":
                    df = df.collect() if hasattr(df, "collect") else df
                    ids = set(df["document_id"].to_list())
                else:
                    ids = set(df["document_id"].tolist())
                engines.setdefault(eng, {"tables": 0, "id_mismatch": []})
                engines[eng]["tables"] += 1
                if ids != sql_ids[t]:
                    engines[eng]["id_mismatch"].append(t)
        except ImportError as e:
            engines[eng] = {"skipped": str(e)}
    s["engines"] = engines

    passed = (ok(live) and ok(exported) and not s["api_documents_not_in_sql"]
              and all(v["live_not_in_parquet"] == 0 and v["parquet_not_in_live"] == 0 and v["rows"] == v["parquet_rows"]
                      for v in s["tables"].values())
              and all(not e.get("id_mismatch") for e in engines.values() if "skipped" not in e)
              and live["rows_matched"] == len(api) - s["api_objects_not_in_store"])
    s["passed"] = passed
    print(json.dumps(s, indent=1, default=str))
    return 0 if passed else 1


if __name__ == "__main__":
    try:
        sys.exit(main())
    except (OSError, urllib.error.URLError, mvs.MvsError) as e:
        print(f"could not run: {e}", file=sys.stderr)
        sys.exit(2)
