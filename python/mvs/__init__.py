"""mvs: read, write, query and search MVS namespaces (spec/format-v2.md), in pure Python.

    import mvs
    plane = mvs.open("s3://bucket/mvs")                 # or a local directory holding ns/<id>/
    ns = plane.namespace()                               # the only namespace, or plane.namespace("ns_...")
    mvs.tables(ns)                                       # {collection: pyarrow.Table}, one commit
    mvs.duckdb("s3://bucket/mvs").sql("SELECT count(*) FROM notes")
    mvs.search("./plane", "multilingual_e5_large_instruct_v1", qvec, k=5)
    w = mvs.open("./plane").writer("ns_demo"); w.upsert("d1", {"title": "hi"}, {"v": [0.1, 0.2]}); w.commit()
"""

from .namespace import Namespace, Plane, Writer, open
from .search import search
from .wal import MvsError, decode_commit, encode_commit

# The names below need pyarrow, an optional dependency, so their modules load on first use: the reader, the
# writer, search and `python -m mvs check` work without it.
_LAZY = {name: "connectors" for name in ("daft", "dataset", "datafusion", "duckdb", "hf", "pandas", "polars", "ray",
                                         "spark", "torch")}
_LAZY.update(lookml="looker", serve="looker", table="table", tables="table")


def __getattr__(name: str):
    mod = _LAZY.get(name)
    if mod is None:
        raise AttributeError(f"module 'mvs' has no attribute {name!r}")
    import importlib

    try:
        importlib.import_module(f".{mod}", __name__)
    except ModuleNotFoundError as e:
        if e.name != "pyarrow" and not (e.name or "").startswith("pyarrow."):
            raise
        raise ImportError(f"mvs.{name} needs pyarrow: pip install 'mvs-format[arrow]'") from None
    # Importing a submodule binds its name on the package (`mvs.table` the module), so rebind every lazy name of
    # every module now loaded, the function over the module of the same name.
    import sys

    for n, m in _LAZY.items():
        loaded = sys.modules.get(f"{__name__}.{m}")
        if loaded is not None:
            globals()[n] = getattr(loaded, n)
    return globals()[name]

__version__ = "0.1.0"
__all__ = ["open", "Plane", "Namespace", "Writer", "tables", "table", "search", "duckdb", "polars", "pandas",
           "datafusion", "ray", "dataset", "daft", "hf", "spark", "torch", "lookml", "serve", "MvsError", "decode_commit", "encode_commit"]
