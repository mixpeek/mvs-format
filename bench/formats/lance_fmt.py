"""Lance datasets on S3 (pylance), with a vector index on `emb`, a BTREE index on `id` and a BITMAP index on
`label`. One variant per vector index, each its own dataset:

  lance-ivfpq-m48   IVF_PQ, num_sub_vectors = dim/16
  lance-ivfpq-m96   IVF_PQ, num_sub_vectors = dim/8
  lance-ivfrq       IVF_RQ (RaBitQ, 5 bits by default), the index Lance's guide says to start with
  lance-hnswsq      IVF_HNSW_SQ
  lance-scan        no vector index: exact flat search (use_index=False) over the rows the scalar indexes
                    select, the plan that suits very selective filters

Tuning, from Lance's docs:
- Vector search guide (index choice, nprobes, refine_factor, ef, search_effort, prefilter):
  https://lance.org/guide/vector_search/ . "Start with IVF_RQ for most workloads"; IVF_PQ and IVF_HNSW_*
  are the alternatives it names.
- Filtered search: the guide calls prefilter=True "usually the desired behavior for metadata-constrained
  retrieval" and says a scalar index on the filter column accelerates it. We use prefilter=True on every
  filtered query, a BTREE on the integer `id` and a BITMAP on the low-cardinality `label`:
  https://lance.org/guide/scalar_indexing/
- IVF partitions: sqrt(n) for the IVF_PQ and IVF_RQ variants (316 on 100K rows, 1,000 on 1M). IVF_HNSW_SQ
  keeps a graph per partition, so it gets fewer, larger partitions (n / 16,384 rounded, at least 1).
- Sizing formulas and object-store IO (64 IO threads by default on cloud stores):
  https://lance.org/guide/performance/
- fast_search stays off (the default), so rows written after the index build are searched with a flat scan
  and W5's new rows are visible. Index maintenance (optimize_indices) is a separate job and is not run.
Every query opens the dataset again with no shared Session, so the metadata and index caches start empty.
"""

from __future__ import annotations

import math

import lance
import numpy as np
import pyarrow as pa

from common import ACCESS_KEY, DIM, PROXY_URL, REGION, SECRET_KEY, filter_sql
from formats.base import Format, read_base

STORAGE = {
    "access_key_id": ACCESS_KEY,
    "secret_access_key": SECRET_KEY,
    "region": REGION,
    "endpoint": PROXY_URL,
    "allow_http": "true",
    "virtual_hosted_style_request": "false",
}

NPROBES = [2, 4, 8, 16, 32, 64, 128, 256, 512]


class Lance(Format):
    exact = False

    def __init__(self, variant: str):
        self.variant = variant
        self.name = f"lance-{variant}"
        self.exact = variant == "scan"

    def _index_args(self, n: int) -> dict:
        sq = max(1, int(round(math.sqrt(n))))
        if self.variant == "ivfpq-m48":
            return {"index_type": "IVF_PQ", "num_partitions": sq, "num_sub_vectors": DIM // 16}
        if self.variant == "ivfpq-m96":
            return {"index_type": "IVF_PQ", "num_partitions": sq, "num_sub_vectors": DIM // 8}
        if self.variant == "ivfrq":
            return {"index_type": "IVF_RQ", "num_partitions": sq}
        if self.variant == "hnswsq":
            return {"index_type": "IVF_HNSW_SQ", "num_partitions": max(1, round(n / 16_384))}
        raise ValueError(self.variant)

    def _build(self, dataset: str, uri: str) -> dict:
        ds = lance.write_dataset(read_base(dataset, batch_rows=65_536), uri, mode="overwrite", storage_options=STORAGE)
        args = None
        if self.variant != "scan":
            args = self._index_args(ds.count_rows())
            ds.create_index("emb", metric="cosine", **args)
        ds.create_scalar_index("id", index_type="BTREE")
        ds.create_scalar_index("label", index_type="BITMAP")
        return {"index": args}

    def sweep(self, n: int) -> list[list[dict]]:
        parts = self._index_args(n)["num_partitions"]
        probes = [p for p in NPROBES if p < parts] + [parts]
        if self.variant == "hnswsq":
            # ef is HNSW's beam; the guide's default is 1.5 * k * refine_factor, floored at 256.
            return [[{"nprobes": p, "ef": ef} for p in probes] for ef in (32, 64, 128, 256, 512)] + [
                [{"nprobes": p, "ef": 256, "refine_factor": 4} for p in probes]
            ]
        if self.variant == "ivfrq":
            # quantized_refine_factor reranks with the index's multi-bit RQ codes without reading the
            # original vectors; the guide's example uses 4. refine_factor reranks with the originals.
            chains = [{"refine_factor": None}, {"quantized_refine_factor": 4}, {"refine_factor": 2},
                      {"refine_factor": 5}, {"quantized_refine_factor": 4, "refine_factor": 2}]
            return [[{"nprobes": p, **c} for p in probes] for c in chains]
        return [[{"nprobes": p, "refine_factor": r} for p in probes] for r in (None, 2, 5, 10, 20)]

    def query_one(self, uri, q, k, flt, params, hydrate=False):
        ds = lance.dataset(uri, storage_options=STORAGE)
        # query_parallelism=-1 searches the probed partitions in parallel. The default (0) takes the
        # sequential path, which on object storage costs one request wave per partition: 78 waves against 29
        # for IVF_RQ with 64 probes, measured at the proxy.
        # metric: an index search uses the index's metric, but a flat search (use_index=False) defaults to L2
        # unless told otherwise, which cost the scan variant a tenth of its recall@10.
        nearest = {"column": "emb", "q": np.asarray(q, dtype=np.float32), "k": int(k), "query_parallelism": -1,
                   "metric": "cosine"}
        if self.variant == "scan":
            nearest["use_index"] = False
        if "nprobes" in params:
            nearest["minimum_nprobes"] = params["nprobes"]
            nearest["nprobes"] = params["nprobes"]
        for key in ("refine_factor", "ef", "search_effort", "quantized_refine_factor"):
            if params.get(key) is not None:
                nearest[key] = params[key]
        where = filter_sql(flt)
        cols = ["id", "text"] if hydrate else ["id"]
        t = ds.to_table(columns=cols, nearest=nearest, filter=where, prefilter=where is not None,
                        disable_scoring_autoprojection=True)
        ids = t.column("id").to_pylist()
        if hydrate:
            return list(zip(ids, t.column("text").to_pylist()))
        return ids

    def _append(self, uri, rows: pa.Table) -> dict:
        lance.write_dataset(rows.select(["id", "emb", "label", "text"]), uri, mode="append", storage_options=STORAGE)
        return {}
