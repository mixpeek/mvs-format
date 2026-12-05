"""Shared settings and helpers for data.py, run.py and the format adapters."""

from __future__ import annotations

import json
import os
import urllib.request
from pathlib import Path

import numpy as np

DIM = 768
SETS = {"small": "cohere_small_100k", "medium": "cohere_medium_1m"}

# The store and the proxy. Keys are RustFS's throwaway defaults, the same ones the CI s3 job uses.
STORE_URL = os.environ.get("MVS_BENCH_STORE", "http://127.0.0.1:9000")
PROXY_URL = os.environ.get("MVS_BENCH_PROXY", "http://127.0.0.1:9100")
BUCKET = os.environ.get("MVS_BENCH_BUCKET", "bench")
ACCESS_KEY = os.environ.get("MVS_BENCH_ACCESS_KEY", "rustfsadmin")
SECRET_KEY = os.environ.get("MVS_BENCH_SECRET_KEY", "rustfsadmin")
REGION = "us-east-1"


def data_root() -> Path:
    return Path(os.environ.get("MVS_BENCH_DATA", "~/.cache/mvs-bench")).expanduser()


def set_dir(set_name: str) -> Path:
    return data_root() / SETS.get(set_name, set_name)


def proxy_hostport() -> str:
    return PROXY_URL.split("://", 1)[1]


def s3_env() -> dict:
    """Environment for child processes and SDKs that read AWS_* variables: every request goes to the proxy."""
    return {
        "AWS_ACCESS_KEY_ID": ACCESS_KEY,
        "AWS_SECRET_ACCESS_KEY": SECRET_KEY,
        "AWS_REGION": REGION,
        "AWS_DEFAULT_REGION": REGION,
        "AWS_ENDPOINT_URL": PROXY_URL,
        "AWS_ALLOW_HTTP": "true",
        "AWS_EC2_METADATA_DISABLED": "true",
    }


def boto_client(direct: bool = True):
    """boto3 S3 client. direct=True talks to RustFS itself, for setup and listing that must not be counted."""
    import boto3
    from botocore.config import Config

    return boto3.client(
        "s3",
        endpoint_url=STORE_URL if direct else PROXY_URL,
        aws_access_key_id=ACCESS_KEY,
        aws_secret_access_key=SECRET_KEY,
        region_name=REGION,
        config=Config(s3={"addressing_style": "path"}, retries={"max_attempts": 3}),
    )


def bytes_at_rest(prefix_uri: str) -> int:
    """Total size of every object under an s3:// prefix, listed straight from the store."""
    bucket, _, prefix = prefix_uri[len("s3://"):].partition("/")
    s3 = boto_client(direct=True)
    total = 0
    for page in s3.get_paginator("list_objects_v2").paginate(Bucket=bucket, Prefix=prefix.rstrip("/") + "/"):
        total += sum(o["Size"] for o in page.get("Contents", []))
    return total


def delete_prefix(prefix_uri: str) -> None:
    bucket, _, prefix = prefix_uri[len("s3://"):].partition("/")
    s3 = boto_client(direct=True)
    for page in s3.get_paginator("list_objects_v2").paginate(Bucket=bucket, Prefix=prefix.rstrip("/") + "/"):
        objs = [{"Key": o["Key"]} for o in page.get("Contents", [])]
        if objs:
            s3.delete_objects(Bucket=bucket, Delete={"Objects": objs})


# ---------------------------------------------------------------- proxy control


def _proxy_get(path: str) -> dict:
    with urllib.request.urlopen(PROXY_URL + path, timeout=30) as r:
        return json.loads(r.read())


def proxy_reset() -> None:
    _proxy_get("/__bench/reset")


def proxy_stats(log: bool = False) -> dict:
    return _proxy_get("/__bench/stats" + ("?log=1" if log else ""))


def proxy_config(rtt_ms: float | None = None, mbps: float | None = None) -> dict:
    q = []
    if rtt_ms is not None:
        q.append(f"rtt_ms={rtt_ms}")
    if mbps is not None:
        q.append(f"mbps={mbps}")
    return _proxy_get("/__bench/config" + ("?" + "&".join(q) if q else ""))


# ---------------------------------------------------------------- labels and filters

# label thresholds over splitmix64(id) % 1_000_000. Buckets are disjoint, so `label = 'pX'` keeps X% of rows.
LABELS = [("p01", 1_000), ("p1", 11_000), ("p10", 111_000), ("p50", 611_000)]
LABEL_OTHER = "other"


def splitmix64(x: np.ndarray) -> np.ndarray:
    z = x.astype(np.uint64) + np.uint64(0x9E3779B97F4A7C15)
    with np.errstate(over="ignore"):
        z = (z ^ (z >> np.uint64(30))) * np.uint64(0xBF58476D1CE4E5B9)
        z = (z ^ (z >> np.uint64(27))) * np.uint64(0x94D049BB133111EB)
        z = z ^ (z >> np.uint64(31))
    return z


def labels_for(ids: np.ndarray) -> np.ndarray:
    h = splitmix64(np.asarray(ids, dtype=np.int64)) % np.uint64(1_000_000)
    out = np.full(len(h), LABEL_OTHER, dtype=object)
    lo = 0
    for name, hi in LABELS:
        out[(h >= lo) & (h < hi)] = name
        lo = hi
    return out


def text_for(ids) -> list[str]:
    return [f"doc {int(i)}" for i in ids]


def filters_for(n: int) -> dict[str, dict | None]:
    """Every filter the workloads use. W2's are VectorDBBench's IntFilter: id >= int(n * filter_rate)
    (vectordb_bench/backend/filter.py; rate 0.01 is neighbors_head_1p, rate 0.99 is neighbors_tail_1p)."""
    return {
        "none": None,
        "head_1p": {"field": "id", "op": "ge", "value": int(n * 0.01)},
        "tail_1p": {"field": "id", "op": "ge", "value": int(n * 0.99)},
        "label_p50": {"field": "label", "op": "eq", "value": "p50"},
        "label_p10": {"field": "label", "op": "eq", "value": "p10"},
        "label_p1": {"field": "label", "op": "eq", "value": "p1"},
        "label_p01": {"field": "label", "op": "eq", "value": "p01"},
    }


def filter_mask(flt: dict | None, ids: np.ndarray, labels: np.ndarray) -> np.ndarray:
    if flt is None:
        return np.ones(len(ids), dtype=bool)
    if flt["field"] == "id" and flt["op"] == "ge":
        return ids >= flt["value"]
    if flt["field"] == "label" and flt["op"] == "eq":
        return labels == flt["value"]
    raise ValueError(flt)


def filter_sql(flt: dict | None) -> str | None:
    """SQL WHERE text, shared by DuckDB and Lance."""
    if flt is None:
        return None
    if flt["op"] == "ge":
        return f"{flt['field']} >= {int(flt['value'])}"
    if flt["op"] == "eq":
        return f"{flt['field']} = '{flt['value']}'"
    raise ValueError(flt)


def filter_arrow(flt: dict | None):
    import pyarrow.compute as pc

    if flt is None:
        return None
    if flt["op"] == "ge":
        return pc.field(flt["field"]) >= flt["value"]
    if flt["op"] == "eq":
        return pc.field(flt["field"]) == flt["value"]
    raise ValueError(flt)


# ---------------------------------------------------------------- exact top-k


def normalize(x: np.ndarray) -> np.ndarray:
    x = np.asarray(x, dtype=np.float32)
    n = np.linalg.norm(x, axis=-1, keepdims=True)
    n[n == 0] = 1
    return x / n


def exact_topk(q: np.ndarray, ids: np.ndarray, vecs: np.ndarray, k: int) -> list[int]:
    """Exact cosine top-k of one query over the rows a scan returned."""
    if len(ids) == 0:
        return []
    s = normalize(vecs) @ normalize(q)
    k = min(k, len(s))
    top = np.argpartition(-s, k - 1)[:k]
    top = top[np.argsort(-s[top], kind="stable")]
    return [int(i) for i in np.asarray(ids)[top]]


def fsl_to_numpy(arr) -> np.ndarray:
    """A pyarrow (large_)list or fixed_size_list column of float32 vectors as an (n, dim) array."""
    import pyarrow as pa

    if isinstance(arr, pa.ChunkedArray):
        arr = arr.combine_chunks() if arr.num_chunks != 1 else arr.chunk(0)
    if len(arr) == 0:
        return np.zeros((0, DIM), dtype=np.float32)
    flat = arr.flatten()
    return np.asarray(flat.to_numpy(zero_copy_only=False), dtype=np.float32).reshape(len(arr), -1)
