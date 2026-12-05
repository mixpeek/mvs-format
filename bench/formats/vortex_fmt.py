"""Vortex files on S3 (vortex-data). No vector index: a scan with the filter pushed into Vortex's own reader,
which prunes with the zone maps (per-chunk min/max statistics) its default layout writes, then exact cosine.

Tuning, from the Vortex docs:
- Default write options ("balance size, read-throughput, and read-latency") over compact(), which favours
  size: https://docs.vortex.dev/api/python/io . The default layout writes per-chunk statistics that the scan
  prunes with: https://docs.vortex.dev/concepts/layouts
- A native object store (vortex.store.S3Store) in place of Python-side IO, as the io page recommends, and the
  predicate pushed into the scan ("the filter columns do not need to be in the projection").
- Reads go through vortex.open_dataset with projection and predicate pushed into each file's scan:
  https://docs.vortex.dev/api/python/dataset
- Rows are written in id order so W2's range filters skip whole chunks.
Commits are new files under the prefix; open_dataset lists the prefix, so a new reader sees them.
"""

from __future__ import annotations

import time

import pyarrow as pa
import vortex as vx
import vortex.expr as ve
import vortex.store as vs

from common import ACCESS_KEY, PROXY_URL, REGION, SECRET_KEY, exact_topk, fsl_to_numpy
from formats.base import Format, read_base, split_uri


def _store(bucket: str) -> "vs.S3Store":
    return vs.S3Store(
        bucket,
        endpoint=PROXY_URL,
        access_key_id=ACCESS_KEY,
        secret_access_key=SECRET_KEY,
        region=REGION,
        virtual_hosted_style_request=False,
        client_options={"allow_http": True},
    )


def _expr(flt):
    # Native Vortex expressions: pyarrow expressions go through Substrait, which has no fixed-size list type.
    if flt is None:
        return None
    if flt["op"] == "ge":
        return ve.column(flt["field"]) >= int(flt["value"])
    if flt["op"] == "eq":
        return ve.column(flt["field"]) == str(flt["value"])
    raise ValueError(flt)


class Vortex(Format):
    name = "vortex"
    exact = True

    def _build(self, dataset: str, uri: str) -> dict:
        bucket, key = split_uri(uri)
        vx.io.write(read_base(dataset, batch_rows=65_536), f"{key}/part-00000.vortex", store=_store(bucket))
        return {}

    def _dataset(self, uri):
        bucket, key = split_uri(uri)
        return vx.open_dataset(f"{key}/", store=_store(bucket))

    def query_one(self, uri, q, k, flt, params, hydrate=False):
        ds = self._dataset(uri)
        f = _expr(flt)
        got = ds.to_table(columns=["id", "emb"], filter=f) if f is not None else ds.to_table(columns=["id", "emb"])
        ids = exact_topk(q, got.column("id").to_numpy(), fsl_to_numpy(got.column("emb")), k)
        if not hydrate:
            return ids
        if not ids:
            return []
        h = ds.to_table(columns=["id", "text"], filter=ve.in_list(ve.column("id"), [int(i) for i in ids]))
        text = dict(zip(h.column("id").to_pylist(), h.column("text").to_pylist()))
        return [(i, text.get(i)) for i in ids]

    def _append(self, uri, rows: pa.Table) -> dict:
        bucket, key = split_uri(uri)
        vx.io.write(rows.select(["id", "emb", "label", "text"]), f"{key}/part-{time.time_ns()}.vortex", store=_store(bucket))
        return {}
