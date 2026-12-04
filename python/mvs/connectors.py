"""Query MVS namespaces from the engines people already use, through Arrow, with no copy to another format.

    import mvs
    con = mvs.duckdb("s3://bucket/mvs", vectors=True)        # each collection a view: SELECT ... FROM notes
    df = mvs.polars("./plane", "notes")                       # a polars LazyFrame
    pdf = mvs.pandas("./plane", "notes")                      # a pandas DataFrame
    ctx = mvs.datafusion("./plane")                           # a DataFusion SessionContext with every collection
    ds = mvs.ray("./plane", "notes")                          # a Ray Dataset
    d = mvs.dataset("./plane", "notes")                       # a pyarrow.dataset.Dataset (what Spark, Daft and others take)

Every call pins one commit (the head, or `at=`) and reads every collection at it. Each takes `namespace=` when the
plane holds several. The engines are optional dependencies, imported only when you call their function.
"""

from __future__ import annotations

from typing import Any

from .namespace import open as open_plane
from .table import tables


def _tables(root, namespace=None, **kw):
    ns = open_plane(root).namespace(namespace)
    return ns, tables(ns, **kw)


def _need(mod: str, extra: str):
    import importlib

    try:
        return importlib.import_module(mod)
    except ImportError:
        raise ImportError(f"this needs {mod}: pip install 'mvs-format[{extra}]'") from None


def duckdb(root, namespace: str | None = None, con=None, **kw):
    """A DuckDB connection where every collection is a view, in the main schema and in a schema named after the
    namespace. Dense vectors are FLOAT[dim], so array_cosine_similarity and array_distance work on them."""
    ddb = _need("duckdb", "duckdb")
    ns, ts = _tables(root, namespace, **kw)
    con = con or ddb.connect()
    con.execute(f'CREATE SCHEMA IF NOT EXISTS "{ns.id}"')
    for name, t in ts.items():
        con.register(f"__mvs_{name}", t)
        cols = []
        for f in t.schema:
            if f.name == "_vectors":
                for v in f.type:
                    dim = (v.metadata or {}).get(b"dim")
                    if dim and (v.metadata or {}).get(b"kind") == b"dense":
                        cols.append(f'"_vectors"."{v.name}"::FLOAT[{int(dim)}] AS "{v.name}"')
            cols.append(f'"{f.name}"')
        sel = ", ".join(cols)
        con.execute(f'CREATE OR REPLACE VIEW "{name}" AS SELECT {sel} FROM "__mvs_{name}"')
        con.execute(f'CREATE OR REPLACE VIEW "{ns.id}"."{name}" AS SELECT {sel} FROM "__mvs_{name}"')
    return con


def polars(root, collection: str | None = None, namespace: str | None = None, **kw):
    pl = _need("polars", "polars")
    ns, ts = _tables(root, namespace, **kw)
    return pl.from_arrow(_one(ts, collection, ns.id)).lazy()


def pandas(root, collection: str | None = None, namespace: str | None = None, **kw):
    _need("pandas", "pandas")
    ns, ts = _tables(root, namespace, **kw)
    return _one(ts, collection, ns.id).to_pandas()


def datafusion(root, namespace: str | None = None, ctx=None, **kw):
    df = _need("datafusion", "datafusion")
    ns, ts = _tables(root, namespace, **kw)
    ctx = ctx or df.SessionContext()
    for name, t in ts.items():
        import pyarrow as pa

        batches = t.to_batches() or [pa.RecordBatch.from_pylist([], schema=t.schema)]
        ctx.register_record_batches(name, [batches])
    return ctx


def ray(root, collection: str | None = None, namespace: str | None = None, **kw):
    r = _need("ray", "ray")
    ns, ts = _tables(root, namespace, **kw)
    return r.data.from_arrow(_one(ts, collection, ns.id))


def dataset(root, collection: str | None = None, namespace: str | None = None, **kw):
    import pyarrow.dataset as pads

    ns, ts = _tables(root, namespace, **kw)
    return pads.dataset(_one(ts, collection, ns.id))


def _one(ts: dict, collection: str | None, ns: str) -> Any:
    if collection is None:
        if len(ts) != 1:
            raise KeyError(f"namespace {ns} has {len(ts)} collections ({', '.join(ts)}); name one")
        return next(iter(ts.values()))
    if collection not in ts:
        raise KeyError(f"no collection {collection!r} in {ns} ({', '.join(ts)})")
    return ts[collection]
