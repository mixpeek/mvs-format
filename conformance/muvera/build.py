"""Writes vectors.json: MUVERA encodings (spec B.10.7) of fixed tokens under several parameter sets, from
python/mvs/muvera.py. mvs-index's tests/muvera_vectors.rs and python/tests/test_multivector.py check that each
implementation gives these floats bit for bit. Run from the repository root: python3 conformance/muvera/build.py"""

import json
import sys
from pathlib import Path

import numpy as np

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "python"))
from mvs_format import muvera  # noqa: E402


def tokens(n: int, dim: int, seed: float) -> np.ndarray:
    i = np.arange(n * dim, dtype=np.float64)
    return np.sin(i * 0.37 + seed).astype(np.float32).reshape(n, dim)


CASES = [
    (muvera.Params(dim=16, k_sim=3, d_proj=8, reps=4, seed=7, fill_empty=True), [(5, 0.1), (1, 2.0), (12, 0.9)]),
    (muvera.Params(dim=16, k_sim=4, d_proj=0, reps=2, seed=2**63 + 5, fill_empty=False), [(3, 0.4), (9, 1.7)]),
    (muvera.Params(dim=128, k_sim=4, d_proj=16, reps=3, seed=0, fill_empty=True), [(32, 0.0), (7, 3.3)]),
    (muvera.Params(dim=8, k_sim=0, d_proj=4, reps=2, seed=1, fill_empty=True), [(4, 0.5)]),
]


def main():
    out = []
    for p, toks in CASES:
        for n, seed in toks:
            t = tokens(n, p.dim, seed)
            out.append({
                "params": p.record(),
                "tokens": {"n": n, "seed": seed, "f32le": t.astype("<f4").tobytes().hex()},
                "query": muvera.fde(t, p, query=True).astype("<f4").tobytes().hex(),
                "document": muvera.fde(t, p, query=False).astype("<f4").tobytes().hex(),
            })
    path = Path(__file__).with_name("vectors.json")
    path.write_text(json.dumps(out, indent=1) + "\n")
    print(f"{len(out)} cases -> {path}")


if __name__ == "__main__":
    main()
