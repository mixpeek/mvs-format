"""Parquet files on S3, queried by DuckDB's httpfs. No vector index: DuckDB scans, pushes the filter into the
Parquet reader (row-group min/max pruning) and computes exact cosine distance for the top k.

Tuning, from DuckDB's own docs:
- Row groups: https://duckdb.org/docs/stable/data/parquet/tips . The default is 122,880 rows; the rule of
  thumb is at least as many row groups per file as CPU threads, and smaller groups help selective queries
  because the reader skips row groups whose min/max statistics cannot match the WHERE clause. Rows are written
  in id order, so W2's id range filters skip whole groups. We use 16,384-row groups (about 50 MB of vectors
  each): seven groups on the 100K set for four threads, and the 1% tail filter reads one of them.
- Filter and projection pushdown into read_parquet:
  https://duckdb.org/docs/stable/data/parquet/overview#partial-reading
- Top-N late materialization is switched off (late_materialization_max_rows = 0). With it on, DuckDB 2.0.1
  plans ORDER BY ... LIMIT k as two scans and fetched every `emb` byte twice (517 MB against 284 MB at rest
  on the 100K set, measured at the proxy). W4 then reads the small `text` column in the same scan.
- S3 secrets and path-style endpoints: https://duckdb.org/docs/stable/core_extensions/httpfs/s3api
Every query opens a new in-memory database, so no metadata or file cache survives between queries; the
external file cache is switched off as well.
"""

from __future__ import annotations

import os
import time

import duckdb
import numpy as np
import pyarrow as pa

from common import ACCESS_KEY, DIM, REGION, SECRET_KEY, filter_sql, proxy_hostport
from formats.base import Format, read_base

ROW_GROUP_ROWS = 16_384
THREADS = int(os.environ.get("MVS_BENCH_THREADS", "4"))


def _connect() -> duckdb.DuckDBPyConnection:
    con = duckdb.connect(config={"threads": THREADS})
    con.execute("LOAD httpfs")
    con.execute("SET enable_external_file_cache = false")
    con.execute("SET parquet_metadata_cache = false")
    con.execute("SET late_materialization_max_rows = 0")
    con.execute(
        f"""CREATE SECRET bench (TYPE s3, KEY_ID '{ACCESS_KEY}', SECRET '{SECRET_KEY}', REGION '{REGION}',
            ENDPOINT '{proxy_hostport()}', URL_STYLE 'path', USE_SSL false)"""
    )
    return con


class ParquetDuckDB(Format):
    name = "parquet"
    exact = True

    def __init__(self):
        c = duckdb.connect()
        c.execute("INSTALL httpfs")
        c.close()

    def _write(self, con, table_or_reader, uri: str, part: str) -> None:
        con.register("src", table_or_reader)
        con.execute(
            f"""COPY (SELECT id, emb::FLOAT[{DIM}] AS emb, label, text FROM src)
                TO '{uri}/{part}.parquet' (FORMAT parquet, ROW_GROUP_SIZE {ROW_GROUP_ROWS}, COMPRESSION zstd)"""
        )
        con.unregister("src")

    def _build(self, dataset: str, uri: str) -> dict:
        con = _connect()
        con.execute(f"SET threads = {THREADS}")
        # One file in id order. DuckDB's COPY keeps insertion order by default (preserve_insertion_order).
        self._write(con, read_base(dataset), uri, "part-00000")
        con.close()
        return {}

    def query_one(self, uri, q, k, flt, params, hydrate=False):
        con = _connect()
        where = filter_sql(flt)
        cols = "id, text" if hydrate else "id"
        sql = (
            f"SELECT {cols} FROM read_parquet('{uri}/*.parquet') "
            + (f"WHERE {where} " if where else "")
            + f"ORDER BY array_cosine_distance(emb::FLOAT[{DIM}], $q::FLOAT[{DIM}]) LIMIT {int(k)}"
        )
        rows = con.execute(sql, {"q": np.asarray(q, dtype=np.float32).tolist()}).fetchall()
        con.close()
        return [(int(r[0]), r[1]) for r in rows] if hydrate else [int(r[0]) for r in rows]

    def _append(self, uri, rows: pa.Table) -> dict:
        con = _connect()
        # Parquet files are immutable; a commit is a new file under the prefix, found by the next reader's LIST.
        self._write(con, rows, uri, f"part-{time.time_ns()}")
        con.close()
        return {}
