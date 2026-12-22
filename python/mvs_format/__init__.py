"""mvs_format: read, write, query and search MVS namespaces (spec/format-v2.md), in pure Python.

    import mvs_format as mvs                             # `import mvs` also works: the name before 0.2.0
    plane = mvs.open("s3://bucket/mvs")                 # or a local directory holding ns/<id>/
    ns = plane.namespace()                               # the only namespace, or plane.namespace("ns_...")
    mvs.tables(ns)                                       # {collection: pyarrow.Table}, one commit
    mvs.duckdb("s3://bucket/mvs").sql("SELECT count(*) FROM notes")
    mvs.search("./plane", "multilingual_e5_large_instruct_v1", qvec, k=5)
    mvs.search_multi("./plane", "colbert", query_tokens, k=5)       # MaxSim over a multi-vector field
    mvs.search_sparse("./plane", "splade", {"indices": [3], "values": [1.0]})   # dot product over a sparse field
    mvs.STRUCTURES                                                   # every vector kind, with a fixture to check against
    w = mvs.open("./plane").writer("ns_demo"); w.upsert("d1", {"title": "hi"}, {"v": [0.1, 0.2]}); w.commit()
"""

import sys as _sys
import types as _types

from .namespace import Namespace, Plane, Writer, open
from . import multivec, muvera
from .search import search, search_multi, search_sparse
from .structures import STRUCTURES, TECHNIQUE_TAGS
from .wal import MvsError, decode_commit, encode_commit

# The names below need pyarrow, an optional dependency, so their modules load on first use: the reader, the
# writer, search and `python -m mvs check` work without it.
_LAZY = {name: "connectors" for name in ("daft", "dataset", "datafusion", "duckdb", "hf", "pandas", "polars", "ray",
                                         "spark", "torch")}
_LAZY.update(lookml="looker", serve="looker", table="table", tables="table")


def __getattr__(name: str):
    mod = _LAZY.get(name)
    if mod is None:
        raise AttributeError(f"module 'mvs_format' has no attribute {name!r}")
    import importlib

    try:
        module = importlib.import_module(f".{mod}", __name__)
    except ModuleNotFoundError as e:
        if e.name != "pyarrow" and not (e.name or "").startswith("pyarrow."):
            raise
        raise ImportError(f"mvs.{name} needs pyarrow: pip install 'mvs-format[arrow]'") from None
    return getattr(module, name)


class _Package(_types.ModuleType):
    """Importing a submodule binds its name on the package, so `import mvs.table` would make `mvs.table` the
    module instead of the function. The lazy names keep meaning the functions."""

    def __setattr__(self, name, value):
        if name in _LAZY and isinstance(value, _types.ModuleType):
            return
        super().__setattr__(name, value)


_sys.modules[__name__].__class__ = _Package

__version__ = "0.2.1"
__all__ = ["open", "Plane", "Namespace", "Writer", "tables", "table", "search", "search_multi", "search_sparse", "STRUCTURES", "TECHNIQUE_TAGS", "multivec", "muvera", "duckdb", "polars", "pandas",
           "datafusion", "ray", "dataset", "daft", "hf", "spark", "torch", "lookml", "serve", "MvsError", "decode_commit", "encode_commit"]
