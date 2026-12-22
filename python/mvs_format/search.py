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


def search_multi(root, field: str, query, k: int = 10, namespace: str | None = None,
                 where: Callable[[dict], bool] | None = None, at: int | None = None, candidate_ids=None,
                 muvera=None, candidates: int = 100) -> list[tuple[str, float, dict]]:
    """Late-interaction (MaxSim) search over multi-vector field `field` (ColBERT, ColPali, ColQwen, ...), with the
    shard's scores: a row whose tokens are still the generation's scores its tok8 rows (multivec.maxsim_rows8), a row
    the log gave tokens scores its exact floats (multivec.maxsim). `query` is n_tokens x dim. `candidate_ids` limits
    the scored rows to those ids. `muvera=mvs_format.muvera.Params(...)` first keeps the `candidates` rows whose
    MUVERA encodings score best against the query's (spec B.10.7), then ranks those by MaxSim. Returns
    [(document_id, score, payload)], best first, ties by id."""
    from . import multivec
    from .generation import current
    from .namespace import apply, matches

    ns = open_plane(root).namespace(namespace)
    gen = current(ns)
    if gen is not None and at is not None and at < gen.frontier:
        ns.documents(at=at)  # refuses, with the reason
    points = ns.documents(at=gen.frontier) if gen is not None else {}
    gf = gen.multi_field(field) if gen is not None else None
    from_gen = set(gf.ids()) if gf is not None else set()
    # Replay the log above the generation, noting which rows stop holding the generation's tokens for the field.
    for c in ns.commits(after=gen.frontier if gen is not None else 0, upto=at):
        for op in c["ops"]:
            if op[0] == "upsert" and field in op[2] or op[0] == "delete":
                from_gen.discard(op[1])
            elif op[0] == "delete_by_filter":
                from_gen -= {i for i, r in points.items() if matches(r["payload"], op[1])}
            elif op[0] == "delete_namespace":
                from_gen.clear()
            apply(points, op)
    keep = None if candidate_ids is None else set(candidate_ids)
    rows = []
    for pid, p in points.items():
        v = p["vectors"].get(field)
        if v is None or np.asarray(v).ndim != 2:
            continue
        if keep is not None and pid not in keep:
            continue
        if where is not None and not where(p["payload"]):
            continue
        rows.append((pid, p, v))
    if muvera is not None and len(rows) > candidates:
        from . import muvera as mv

        qf = mv.fde(query, muvera, query=True)
        fs = np.array([float(mv.fde(v, muvera, query=False) @ qf) for _, _, v in rows])
        rows = [rows[i] for i in np.argsort(-fs, kind="stable")[:candidates]]
    hits, pays = [], {}
    for pid, p, v in rows:
        if pid in from_gen:
            s = multivec.maxsim_rows8(query, gf.rows8(pid), gf.get(pid)["dim"])
        else:
            s = multivec.maxsim(query, v)
        hits.append((pid, s))
        pays[pid] = p["payload"]
    return [(i, s, pays[i]) for i, s in multivec.rank(hits, k)]


def sparse_dot(query: dict, doc: dict) -> float:
    """Dot product of two sparse vectors (`{"indices": [...], "values": [...]}`) over the indices they share, in
    float32 values summed as float64."""
    q = dict(zip(np.asarray(query["indices"], np.uint32).tolist(), np.asarray(query["values"], np.float32).tolist()))
    return float(sum(q.get(i, 0.0) * v for i, v in zip(np.asarray(doc["indices"], np.uint32).tolist(),
                                                        np.asarray(doc["values"], np.float32).tolist())))


def search_sparse(root, field: str, query: dict, k: int = 10, namespace: str | None = None,
                  where: Callable[[dict], bool] | None = None, at: int | None = None) -> list[tuple[str, float, dict]]:
    """Exhaustive search over sparse field `field` by dot product. Sparse values live only in the log (spec B.11), so
    this reads every document the namespace holds at `at`. Returns [(document_id, score, payload)], best first, ties
    by id; documents sharing no index with the query score 0 and still rank."""
    ns = open_plane(root).namespace(namespace)
    hits = []
    for pid, p in ns.documents(at=at).items():
        v = p["vectors"].get(field)
        if not isinstance(v, dict) or (where is not None and not where(p["payload"])):
            continue
        hits.append((pid, sparse_dot(query, v), p["payload"]))
    hits.sort(key=lambda h: (-h[1], h[0].encode("utf-8")))
    return hits[:k]
