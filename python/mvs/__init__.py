"""mvs: read, write, query and search MVS namespaces (spec/format-v2.md), in pure Python.

    import mvs
    plane = mvs.open("s3://bucket/mvs")                 # or a local directory holding ns/<id>/
    ns = plane.namespace()                               # the only namespace, or plane.namespace("ns_...")
    mvs.tables(ns)                                       # {collection: pyarrow.Table}, one commit
    mvs.duckdb("s3://bucket/mvs").sql("SELECT count(*) FROM notes")
    mvs.search("./plane", "multilingual_e5_large_instruct_v1", qvec, k=5)
    w = mvs.open("./plane").writer("ns_demo"); w.upsert("d1", {"title": "hi"}, {"v": [0.1, 0.2]}); w.commit()
"""

from .connectors import daft, dataset, datafusion, duckdb, hf, pandas, polars, ray, spark, torch
from .looker import lookml, serve
from .namespace import Namespace, Plane, Writer, open
from .search import search
from .table import table, tables
from .wal import MvsError, decode_commit, encode_commit

__version__ = "0.1.0"
__all__ = ["open", "Plane", "Namespace", "Writer", "tables", "table", "search", "duckdb", "polars", "pandas",
           "datafusion", "ray", "dataset", "daft", "hf", "spark", "torch", "lookml", "serve", "MvsError", "decode_commit", "encode_commit"]
