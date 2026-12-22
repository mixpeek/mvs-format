"""Vector search over a namespace, straight from its objects: no server, exact (a matrix product).

    import mvs
    hits = mvs.search("s3://bucket/mvs", "multilingual_e5_large_instruct_v1", query_vector, k=10,
                      where=lambda doc: doc.get("topic") == "food")

Returns [(document_id, score, payload)], best first. `metric` is cosine (the default), dot or l2 (negated distance).
"""

from __future__ import annotations

from typing import Callable

import numpy as np

from .namespace import open as open_plane


def points(ns, vector_name: str, at: int | None = None, where: Callable[[dict], bool] | None = None):
    """(point ids, payloads, float32 matrix) of the points that carry a dense vector under `vector_name`."""
    ids, mat, pays = [], [], []
    for pid, p in ns.documents(at=at).items():
        v = p["vectors"].get(vector_name)
        if v is None or isinstance(v, dict) or np.asarray(v).ndim != 1:
            continue
        if where is not None and not where(p["payload"]):
            continue
        ids.append(pid)
        mat.append(np.asarray(v, np.float32))
        pays.append(p["payload"])
    return ids, pays, (np.stack(mat) if mat else np.zeros((0, 0), np.float32))


def top_k(ids: list, pays: list, m: np.ndarray, query, k: int, metric: str = "cosine", vector_name: str = "",
          mask: np.ndarray | None = None) -> list[tuple[str, float, dict]]:
    """The k best rows of m for the query, best first; rows where mask is False are left out."""
    if not ids:
        return []
    q = np.asarray(query, np.float32)
    if m.shape[1] != q.shape[0]:
        raise ValueError(f"{vector_name}: the query has {q.shape[0]} dimensions, the documents {m.shape[1]}")
    if metric == "cosine":
        s = (m / np.clip(np.linalg.norm(m, axis=1, keepdims=True), 1e-12, None)) @ (q / max(np.linalg.norm(q), 1e-12))
    elif metric == "dot":
        s = m @ q
    elif metric == "l2":
        s = -np.linalg.norm(m - q, axis=1)
    else:
        raise ValueError(f"metric {metric!r}: use cosine, dot or l2")
    if mask is not None:
        s = np.where(mask, s, -np.inf)
    top = [i for i in np.argsort(-s)[:k] if np.isfinite(s[i])]
    return [(ids[i], float(s[i]), pays[i]) for i in top]


def search(root, vector_name: str, query, k: int = 10, namespace: str | None = None, metric: str = "cosine",
           where: Callable[[dict], bool] | None = None, at: int | None = None) -> list[tuple[str, float, dict]]:
    ns = open_plane(root).namespace(namespace)
    ids, pays, m = points(ns, vector_name, at, where)
    return top_k(ids, pays, m, query, k, metric, vector_name)
