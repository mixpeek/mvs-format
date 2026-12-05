"""Format adapters. `available()` returns every one whose library imports (and MVS when $MVS_INDEX_BIN is set)."""

from __future__ import annotations

import importlib
import os
import sys

FACTORIES = {
    "mvs": ("formats.mvs", "MVS", ()),
    "mvs-pinned": ("formats.mvs", "MVSPinned", ()),
    "mvs-rq4": ("formats.mvs", "MVSRq4", ()),
    "mvs-rq4-pinned": ("formats.mvs", "MVSRq4Pinned", ()),
    "lance-ivfpq-m48": ("formats.lance_fmt", "Lance", ("ivfpq-m48",)),
    "lance-ivfpq-m96": ("formats.lance_fmt", "Lance", ("ivfpq-m96",)),
    "lance-ivfrq": ("formats.lance_fmt", "Lance", ("ivfrq",)),
    "lance-hnswsq": ("formats.lance_fmt", "Lance", ("hnswsq",)),
    "lance-scan": ("formats.lance_fmt", "Lance", ("scan",)),
    "parquet": ("formats.parquet_duckdb", "ParquetDuckDB", ()),
    "iceberg": ("formats.iceberg", "Iceberg", ()),
    "vortex": ("formats.vortex_fmt", "Vortex", ()),
    "arrow-ipc": ("formats.arrow_ipc", "ArrowIPC", ()),
}


def make(name: str):
    mod, cls, args = FACTORIES[name]
    return getattr(importlib.import_module(mod), cls)(*args)


def available(names: list[str] | None = None) -> list:
    out = []
    for name in names or list(FACTORIES):
        if name.startswith("mvs") and not os.environ.get("MVS_INDEX_BIN") and not names:
            continue
        try:
            out.append(make(name))
        except (ImportError, NotImplementedError) as e:
            print(f"skipping {name}: {e}", file=sys.stderr)
    return out
