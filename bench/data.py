"""Download a VectorDBBench Cohere set and prepare everything the workloads need.

Output in $MVS_BENCH_DATA/<set>/ (default ~/.cache/mvs-bench):

  train.parquet, test.parquet, neighbors*.parquet   as shipped by VectorDBBench
  base.parquet     id int64, emb fixed_size_list<float32, 768>, label string, text string
  queries.npy      the 1,000 test queries, float32
  gt.npz           exact cosine top 100 per query for every filter: ids_<f>, dist_<f>
  append.parquet   W5's 1,000 new rows (10 commits of 100), same schema plus `commit`
  w5.npz           per commit, the 10 query indexes that commit targets and their exact top 10 after it
  meta.json        row count, filters, label counts, and the check of our W2 ground truth against VectorDBBench's

Filters (see common.filters_for): W2 is VectorDBBench's IntFilter, `id >= int(n * rate)`, with rate 0.01 for
neighbors_head_1p (keeps 99%) and 0.99 for neighbors_tail_1p (keeps 1%). W3's keyword `label` comes from
splitmix64(id) % 1e6 cut into disjoint buckets, so `label = 'p50'|'p10'|'p1'|'p01'` keeps 50%, 10%, 1%, 0.1%.

Ground truth is computed in chunks of rows so peak memory stays under 2 GB on the 1M set.
"""

from __future__ import annotations

import argparse
import json
import sys
import time
import urllib.request
from pathlib import Path

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

from common import DIM, SETS, filter_mask, filters_for, fsl_to_numpy, labels_for, normalize, set_dir, text_for

BASE_URL = "https://assets.zilliz.com/benchmark"
FILES = ["train", "test", "neighbors", "neighbors_head_1p", "neighbors_tail_1p"]
TOPK = 100
CHUNK_ROWS = 25_000
W5_COMMITS, W5_ROWS, W5_QUERIES = 10, 100, 10

SCHEMA = pa.schema(
    [
        ("id", pa.int64()),
        ("emb", pa.list_(pa.float32(), DIM)),
        ("label", pa.string()),
        ("text", pa.string()),
    ]
)


def download(set_name: str) -> Path:
    d = set_dir(set_name)
    d.mkdir(parents=True, exist_ok=True)
    for f in FILES:
        dst = d / f"{f}.parquet"
        if dst.exists():
            continue
        url = f"{BASE_URL}/{SETS[set_name]}/{f}.parquet"
        print(f"downloading {url}", file=sys.stderr)
        tmp = dst.with_suffix(".parquet.part")
        with urllib.request.urlopen(url) as r, open(tmp, "wb") as out:
            while chunk := r.read(1 << 22):
                out.write(chunk)
        tmp.rename(dst)
    return d


def table_from(ids: np.ndarray, vecs: np.ndarray, extra: dict | None = None) -> pa.Table:
    emb = pa.FixedSizeListArray.from_arrays(pa.array(np.ascontiguousarray(vecs, dtype=np.float32).ravel()), DIM)
    cols = {
        "id": pa.array(ids, pa.int64()),
        "emb": emb,
        "label": pa.array(labels_for(ids).tolist(), pa.string()),
        "text": pa.array(text_for(ids), pa.string()),
    }
    if extra:
        cols.update(extra)
    return pa.table(cols)


def iter_train(d: Path):
    # The 1M train file is one 3 GB row group. A buffered, non-prebuffered reader decodes it page by page
    # instead of loading the whole column chunk.
    pf = pq.ParquetFile(d / "train.parquet", buffer_size=8 << 20, pre_buffer=False)
    for b in pf.iter_batches(batch_size=CHUNK_ROWS, columns=["id", "emb"]):
        yield b.column(0).to_numpy().astype(np.int64), fsl_to_numpy(b.column(1))


def merge_topk(best_s, best_i, s, ids):
    """Keep the TOPK highest scores per query row of `s` (nq, m), merged with the running best."""
    cs = np.concatenate([best_s, s], axis=1)
    ci = np.concatenate([best_i, np.broadcast_to(ids, s.shape)], axis=1)
    k = min(TOPK, cs.shape[1])
    part = np.argpartition(-cs, k - 1, axis=1)[:, :k]
    return np.take_along_axis(cs, part, 1), np.take_along_axis(ci, part, 1)


def prepare(set_name: str) -> None:
    d = download(set_name)
    t0 = time.time()
    test = pq.read_table(d / "test.parquet")
    queries = fsl_to_numpy(test.column("emb"))
    np.save(d / "queries.npy", queries)
    qn = normalize(queries)
    nq = len(qn)

    pf = pq.ParquetFile(d / "train.parquet")
    n = pf.metadata.num_rows
    flts = filters_for(n)
    best = {f: (np.full((nq, 0), -np.inf, np.float32), np.zeros((nq, 0), np.int64)) for f in flts}
    label_counts: dict[str, int] = {}
    norm_sum, norm_n = 0.0, 0

    writer = pq.ParquetWriter(d / "base.parquet.part", SCHEMA, compression="zstd")
    for ids, vecs in iter_train(d):
        writer.write_table(table_from(ids, vecs), row_group_size=CHUNK_ROWS)
        labels = labels_for(ids)
        for lab, c in zip(*np.unique(labels, return_counts=True)):
            label_counts[str(lab)] = label_counts.get(str(lab), 0) + int(c)
        norms = np.linalg.norm(vecs, axis=1)
        norm_sum += float(norms.sum())
        norm_n += len(norms)
        s = qn @ normalize(vecs).T  # (nq, chunk)
        for f, flt in flts.items():
            m = filter_mask(flt, ids, labels)
            if not m.any():
                continue
            bs, bi = best[f]
            best[f] = merge_topk(bs, bi, s[:, m], ids[m])
        print(f"  ground truth: {ids[-1] + 1:,} / {n:,} rows", file=sys.stderr)
    writer.close()
    (d / "base.parquet.part").rename(d / "base.parquet")

    gt = {}
    for f, (bs, bi) in best.items():
        order = np.argsort(-bs, axis=1, kind="stable")
        gt[f"ids_{f}"] = np.take_along_axis(bi, order, 1)
        gt[f"dist_{f}"] = 1.0 - np.take_along_axis(bs, order, 1)
    np.savez(d / "gt.npz", **gt)

    check = verify_against_vdbbench(d, gt)
    w5 = make_w5(d, n, queries, gt, mean_norm=norm_sum / norm_n)
    meta = {
        "set": SETS[set_name],
        "rows": n,
        "dim": DIM,
        "queries": nq,
        "filters": flts,
        "label_counts": label_counts,
        "vdbbench_check": check,
        "w5": w5,
        "seconds": round(time.time() - t0, 1),
    }
    (d / "meta.json").write_text(json.dumps(meta, indent=2))
    print(json.dumps({k: meta[k] for k in ("rows", "label_counts", "vdbbench_check", "seconds")}, indent=2))


def verify_against_vdbbench(d: Path, gt: dict) -> dict:
    """Recall of our exact top 10 and top 100 against VectorDBBench's shipped neighbors files."""
    out = {}
    for f, fname in [("none", "neighbors"), ("head_1p", "neighbors_head_1p"), ("tail_1p", "neighbors_tail_1p")]:
        t = pq.read_table(d / f"{fname}.parquet")
        order = np.argsort(t.column("id").to_numpy())
        theirs = [np.asarray(x) for x in t.column("neighbors_id").to_pylist()]
        theirs = [theirs[i] for i in order]
        ours = gt[f"ids_{f}"]
        r10 = np.mean([len(set(ours[q, :10]) & set(theirs[q][:10])) / 10 for q in range(len(ours))])
        r100 = np.mean([len(set(ours[q, :100]) & set(theirs[q][:100])) / 100 for q in range(len(ours))])
        exact10 = np.mean([list(ours[q, :10]) == list(theirs[q][:10]) for q in range(len(ours))])
        out[f] = {"recall_at_10": round(float(r10), 5), "recall_at_100": round(float(r100), 5),
                  "identical_top10_order": round(float(exact10), 4)}
    return out


def make_w5(d: Path, n: int, queries: np.ndarray, gt: dict, mean_norm: float) -> dict:
    """W5: ten commits of 100 rows. Commit c adds 10 rows near each of 10 test queries (900 + 10c + j), at
    cosine 0.96 down to 0.55, so some of them enter that query's top 10 and some do not. The ground truth is
    the exact top 10 over the base rows and every row committed so far."""
    rng = np.random.default_rng(20261204)
    qn = normalize(queries)
    rows_ids, rows_vecs, rows_commit = [], [], []
    w5 = {}
    spread = np.linspace(0.3, 1.5, W5_ROWS // W5_QUERIES)
    for c in range(W5_COMMITS):
        qidx = np.arange(900 + c * W5_QUERIES, 900 + (c + 1) * W5_QUERIES)
        for j, qi in enumerate(qidx):
            g = normalize(rng.standard_normal((len(spread), DIM)).astype(np.float32))
            v = normalize(qn[qi][None, :] + spread[:, None] * g) * mean_norm
            base_id = n + c * W5_ROWS + j * len(spread)
            rows_ids.append(np.arange(base_id, base_id + len(spread)))
            rows_vecs.append(v.astype(np.float32))
            rows_commit.append(np.full(len(spread), c))
        all_ids = np.concatenate(rows_ids)
        all_vecs = normalize(np.concatenate(rows_vecs))
        truth = []
        for qi in qidx:
            base_ids = gt["ids_none"][qi]
            base_s = 1.0 - gt["dist_none"][qi]
            new_s = all_vecs @ qn[qi]
            s = np.concatenate([base_s, new_s])
            i = np.concatenate([base_ids, all_ids])
            top = np.argsort(-s, kind="stable")[:10]
            truth.append(i[top])
        w5[f"q_{c}"] = qidx
        w5[f"gt_{c}"] = np.stack(truth)
    np.savez(d / "w5.npz", **w5)
    ids = np.concatenate(rows_ids)
    t = table_from(ids, np.concatenate(rows_vecs), {"commit": pa.array(np.concatenate(rows_commit), pa.int32())})
    pq.write_table(t, d / "append.parquet")
    fresh = [int(np.isin(w5[f"gt_{c}"], ids).sum()) for c in range(W5_COMMITS)]
    return {"rows": int(len(ids)), "new_rows_in_gt_top10_per_commit": fresh}


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--set", choices=sorted(SETS), default="small")
    p.add_argument("--download-only", action="store_true")
    a = p.parse_args()
    if a.download_only:
        download(a.set)
    else:
        prepare(a.set)


if __name__ == "__main__":
    main()
