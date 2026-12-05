"""The interface every format adapter implements.

build(dataset, uri)   write base.parquet's rows and every index to `uri`, through the proxy
query(uri, vectors, k, filter, params)   ids per query, each query from a fresh, cold reader
append(uri, rows)     commit `rows` so a new reader sees them
sweep(n)              the search settings to try, as chains ordered from cheapest to dearest

The runner measures bytes, requests and round trips at the proxy. Adapters only report wall time and what
the proxy cannot see.
"""

from __future__ import annotations

import resource
import time
from typing import Callable

import pyarrow as pa
import pyarrow.parquet as pq

from common import BUCKET, bytes_at_rest, proxy_reset, proxy_stats

BATCH_ROWS = 16_384


class Format:
    name = "base"
    # True when the format has no vector index: it scans, computes exact cosine and needs no sweep.
    exact = False

    # ---- to implement
    def _build(self, dataset: str, uri: str) -> dict:
        raise NotImplementedError

    def query_one(self, uri: str, q, k: int, flt: dict | None, params: dict, hydrate: bool = False):
        """One cold query. Returns a list of ids, or of (id, text) pairs when hydrate is set."""
        raise NotImplementedError

    def _append(self, uri: str, rows: pa.Table) -> dict:
        raise NotImplementedError

    def sweep(self, n: int) -> list[list[dict]]:
        return [[{}]]

    # ---- shared
    def build(self, dataset: str, uri: str) -> dict:
        """dataset is the path of base.parquet. Returns seconds, peak_rss, bytes_at_rest, puts."""
        proxy_reset()
        t0 = time.perf_counter()
        extra = self._build(dataset, uri) or {}
        seconds = time.perf_counter() - t0
        st = proxy_stats()
        return {
            "seconds": round(seconds, 2),
            # ru_maxrss is in KiB on Linux; the runner calls build in a fresh child process.
            "peak_rss": resource.getrusage(resource.RUSAGE_SELF).ru_maxrss * 1024,
            "bytes_at_rest": bytes_at_rest(uri),
            "puts": st["puts"],
            "bytes_written": st["bytes_in"],
            "requests": st["requests"],
            **extra,
        }

    def query(self, uri, vectors, k, flt, params, hydrate=False, each: Callable | None = None) -> list:
        out = []
        for q in vectors:
            if each:
                each("before")
            out.append(self.query_one(uri, q, k, flt, params, hydrate=hydrate))
            if each:
                each("after")
        return out

    def append(self, uri: str, rows: pa.Table) -> dict:
        proxy_reset()
        t0 = time.perf_counter()
        extra = self._append(uri, rows) or {}
        seconds = time.perf_counter() - t0
        st = proxy_stats()
        return {"seconds": round(seconds, 4), "puts": st["puts"], "gets": st["gets"], "bytes_written": st["bytes_in"],
                "round_trips": st["round_trips"], "requests": st["requests"], **extra}


def read_base(dataset: str, batch_rows: int = BATCH_ROWS, columns=None) -> pa.RecordBatchReader:
    pf = pq.ParquetFile(dataset, buffer_size=8 << 20, pre_buffer=False)
    schema = pf.schema_arrow if columns is None else pa.schema([pf.schema_arrow.field(c) for c in columns])
    return pa.RecordBatchReader.from_batches(schema, pf.iter_batches(batch_size=batch_rows, columns=columns))


def as_list_emb(batch_or_table):
    """emb as list<float32> for engines without a fixed-size list type (Iceberg)."""
    t = batch_or_table
    i = t.schema.get_field_index("emb")
    return t.set_column(i, pa.field("emb", pa.list_(pa.float32())), t.column(i).cast(pa.list_(pa.float32())))


def split_uri(uri: str) -> tuple[str, str]:
    bucket, _, key = uri[len("s3://"):].partition("/")
    assert bucket == BUCKET or bucket, uri
    return bucket, key.rstrip("/")
