"""MUVERA candidates over multi-vector fields (spec B.10.7), candidate_ids in search_multi, and the format-3
generation mvs-index writes (conformance/index/multi-ns_mvconf) read by this library."""

import json
from pathlib import Path

import numpy as np

import mvs_format as mvs
from mvs_format import multivec, muvera
from mvs_format.generation import current

ROOT = Path(__file__).resolve().parents[2]
CASE = ROOT / "conformance" / "index" / "multi-ns_mvconf"


def toks(n, dim, seed):
    return np.sin(np.arange(n * dim) * 0.37 + seed).astype(np.float32).reshape(n, dim)


def test_muvera_matches_the_conformance_vectors():
    cases = json.loads((ROOT / "conformance" / "muvera" / "vectors.json").read_text())
    assert len(cases) >= 8
    for c in cases:
        p = muvera.Params.from_record(c["params"])
        t = np.frombuffer(bytes.fromhex(c["tokens"]["f32le"]), "<f4").reshape(c["tokens"]["n"], p.dim)
        assert muvera.fde(t, p, query=True).astype("<f4").tobytes().hex() == c["query"]
        assert muvera.fde(t, p, query=False).astype("<f4").tobytes().hex() == c["document"]


def test_muvera_candidates_find_what_exact_maxsim_finds(tmp_path):
    w = mvs.open(tmp_path).writer("ns_mv")
    docs = {f"d{i:03}": np.random.default_rng(i).standard_normal((8, 32)).astype(np.float32) for i in range(150)}
    for k, v in docs.items():
        w.upsert(k, {"collection_id": "c"}, {"colbert": v})
    w.commit()
    p = muvera.Params(dim=32, k_sim=3, d_proj=8, reps=10, seed=3)
    for k in ("d007", "d042", "d120"):
        q = docs[k][:4] + np.float32(0.05) * np.random.default_rng(99).standard_normal((4, 32)).astype(np.float32)
        exact = mvs.search_multi(tmp_path, "colbert", q, k=1)
        fast = mvs.search_multi(tmp_path, "colbert", q, k=1, muvera=p, candidates=20)
        assert exact[0][0] == fast[0][0] == k
        assert exact[0][1] == fast[0][1]


def test_candidate_ids_limit_the_scored_rows(tmp_path):
    w = mvs.open(tmp_path).writer("ns_mv")
    for i in range(6):
        w.upsert(f"d{i}", {"collection_id": "c"}, {"colbert": toks(3, 8, i)})
    w.commit()
    hits = mvs.search_multi(tmp_path, "colbert", toks(2, 8, 0), k=10, candidate_ids=["d1", "d4", "missing"])
    assert {h[0] for h in hits} == {"d1", "d4"}


def test_the_index_written_multi_vector_generation_reads_exactly():
    ns = mvs.open(CASE).namespace("ns_mvconf")
    g = current(ns)
    assert g.meta["format"] == 3 and set(g.meta["multi"]) == {"colbert"}
    lines = [json.loads(line) for line in (CASE / "source" / "colbert.jsonl").read_text().splitlines()]
    src = {r["id"]: np.asarray(r["tokens"], np.float32) for r in lines}
    f = g.multi_field("colbert")
    assert sorted(f.ids()) == sorted(src)
    for k, v in src.items():
        assert np.array_equal(f.tokens(k), v)
        # Rust's tok8 rows are this library's, byte for byte (one token is all zeros: amax 0)
        assert f.rows8(k) == multivec.encode_rows(v)[0]
    docs = ns.documents()
    assert all(np.array_equal(docs[k]["vectors"]["colbert"], v) for k, v in src.items())
    first = sorted(src)[0]
    assert mvs.search_multi(CASE, "colbert", src[first][:2], k=1)[0][0] == first
