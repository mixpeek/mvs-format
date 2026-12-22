"""Query MVS namespaces from the engines people already use, through Arrow, with no copy to another format.

    import mvs
    con = mvs.duckdb("s3://bucket/mvs", vectors=True)        # each collection a view: SELECT ... FROM notes
    df = mvs.polars("./plane", "notes")                       # a polars LazyFrame
    pdf = mvs.pandas("./plane", "notes")                      # a pandas DataFrame
    ctx = mvs.datafusion("./plane")                           # a DataFusion SessionContext with every collection
    ds = mvs.ray("./plane", "notes")                          # a Ray Dataset
    d = mvs.dataset("./plane", "notes")                       # a pyarrow.dataset.Dataset
    mvs.daft("./plane", "notes")                              # a Daft DataFrame
    mvs.hf("./plane", "notes")                                # a Hugging Face datasets.Dataset
    mvs.spark(spark, "./plane", "notes")                      # a Spark DataFrame (Arrow-enabled conversion)
    mvs.torch("./plane", "notes", "e")                        # a torch Dataset of (vector, document_id)

Every call pins one commit (the head, or `at=`) and reads every collection at it. Each takes `namespace=` when the
plane holds several. The engines are optional dependencies, imported only when you call their function.
"""

from __future__ import annotations

from typing import Any

from .namespace import open as open_plane
from .table import is_json, tables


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
    views(con, ns.id, ts)
    return con


def views(con, schema: str, ts: dict) -> None:
    """Register each Arrow table on a DuckDB connection and (re)create its view in main and in `schema`."""
    con.execute(f'CREATE SCHEMA IF NOT EXISTS "{schema}"')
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
            elif is_json(f.metadata):  # JSON text, as DuckDB's JSON type: DuckDB 1.3 reads `arrow.json` as VARCHAR
                cols.append(f'"{f.name}"::JSON AS "{f.name}"')
            else:
                cols.append(f'"{f.name}"')
        sel = ", ".join(cols)
        con.execute(f'CREATE OR REPLACE VIEW "{name}" AS SELECT {sel} FROM "__mvs_{name}"')
        con.execute(f'CREATE OR REPLACE VIEW "{schema}"."{name}" AS SELECT {sel} FROM "__mvs_{name}"')


def _without_extensions(t):
    """The table with Arrow extension tags dropped from its field metadata, for engines that refuse an extension
    type they do not know (Polars 1.33 refuses `arrow.json`). JSON columns stay utf8 and keep `mvs.encoding`."""
    import pyarrow as pa

    def strip(f):
        m = {k: v for k, v in (f.metadata or {}).items() if not k.startswith(b"ARROW:extension:")}
        return f.with_metadata(m or None)

    return t.cast(pa.schema([strip(f) for f in t.schema], metadata=t.schema.metadata))


def polars(root, collection: str | None = None, namespace: str | None = None, **kw):
    pl = _need("polars", "polars")
    ns, ts = _tables(root, namespace, **kw)
    return pl.from_arrow(_without_extensions(_one(ts, collection, ns.id))).lazy()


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


def daft(root, collection: str | None = None, namespace: str | None = None, **kw):
    d = _need("daft", "daft")
    ns, ts = _tables(root, namespace, **kw)
    return d.from_arrow(_one(ts, collection, ns.id))


def hf(root, collection: str | None = None, namespace: str | None = None, **kw):
    """A Hugging Face datasets.Dataset over the same Arrow table (no copy)."""
    ds = _need("datasets", "hf")
    ns, ts = _tables(root, namespace, **kw)
    return ds.Dataset(_one(ts, collection, ns.id))


def spark(session, root, collection: str | None = None, namespace: str | None = None, **kw):
    """A Spark DataFrame. Uses Spark's Arrow path (spark.sql.execution.arrow.pyspark.enabled) when it is on."""
    ns, ts = _tables(root, namespace, **kw)
    t = _one(ts, collection, ns.id)
    if hasattr(session, "createDataFrame") and hasattr(session.conf, "get"):
        try:
            session.conf.set("spark.sql.execution.arrow.pyspark.enabled", "true")
        except Exception:
            pass
    return session.createDataFrame(t.to_pandas())


def torch(root, collection: str | None = None, vector: str | None = None, namespace: str | None = None, **kw):
    """A torch.utils.data.Dataset of (vector tensor, document_id) for one dense vector index."""
    th = _need("torch", "torch")
    import numpy as np

    ns, ts = _tables(root, namespace, vectors=True, **kw)
    t = _one(ts, collection, ns.id)
    vs = t.column("_vectors").combine_chunks()
    names = [f.name for f in vs.type]
    name = vector or (names[0] if len(names) == 1 else None)
    if name not in names:
        raise KeyError(f"name a vector index: {', '.join(names)}")
    col = vs.field(name)
    ids = t.column("document_id").to_pylist()
    rows = [(i, np.asarray(v, np.float32)) for i, v in zip(ids, col.to_pylist()) if v is not None]

    class _D(th.utils.data.Dataset):
        def __len__(self):
            return len(rows)

        def __getitem__(self, k):
            return th.from_numpy(rows[k][1]), rows[k][0]

    return _D()


def _one(ts: dict, collection: str | None, ns: str) -> Any:
    if collection is None:
        if len(ts) != 1:
            raise KeyError(f"namespace {ns} has {len(ts)} collections ({', '.join(ts)}); name one")
        return next(iter(ts.values()))
    if collection not in ts:
        raise KeyError(f"no collection {collection!r} in {ns} ({', '.join(ts)})")
    return ts[collection]
