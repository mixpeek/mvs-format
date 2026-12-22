"""MUVERA fixed dimensional encodings (spec/format-v2.md B.10.7): one dense vector per multi-vector, so a dense index
finds the candidates and MaxSim (B.10.5) ranks them.

    p = muvera.Params(dim=128, k_sim=4, d_proj=16, reps=20, seed=7)
    d = muvera.fde(doc_tokens, p, query=False)     # float32 (reps * 2**k_sim * d_proj,)
    q = muvera.fde(query_tokens, p, query=True)
    float(q @ d)                                    # approximates the MaxSim of the two (Dhulipala et al., 2024)

Every random choice is a bit of xxh3-64 with the field's seed, so this module, mvs-index's `muvera` (Rust) and any
other implementation of B.10.7 give the same floats, bit for bit: conformance/muvera/vectors.json pins them.
"""

from __future__ import annotations

from dataclasses import asdict, dataclass

import numpy as np
import xxhash

SIMHASH, PROJECT = 1, 2


@dataclass(frozen=True)
class Params:
    """A field's encoding. `d_proj` 0 keeps each token's `dim` coordinates (no projection)."""
    dim: int
    k_sim: int = 4
    d_proj: int = 16
    reps: int = 20
    seed: int = 0
    fill_empty: bool = True

    def __post_init__(self):
        if self.dim <= 0 or not 0 <= self.k_sim <= 8 or self.reps <= 0 or not 0 <= self.d_proj <= self.dim:
            raise ValueError(f"muvera params out of range: {self}")
        if not 0 <= self.seed < 1 << 64:
            raise ValueError("seed is a u64")

    @property
    def block(self) -> int:
        return self.d_proj or self.dim

    @property
    def out_dim(self) -> int:
        return self.reps * (1 << self.k_sim) * self.block

    def record(self) -> dict:
        """The `candidates` record meta.json's MultiRef carries (B.10.7), without `field`."""
        return {"technique": "muvera", "version": 1, **asdict(self)}

    @classmethod
    def from_record(cls, r: dict) -> "Params":
        if r.get("technique") != "muvera" or int(r.get("version", 0)) != 1:
            raise ValueError(f"candidates {r.get('technique')!r} version {r.get('version')}: this reader knows muvera 1")
        return cls(int(r["dim"]), int(r["k_sim"]), int(r["d_proj"]), int(r["reps"]), int(r["seed"]),
                   bool(r["fill_empty"]))


def _signs(tag: int, rep: int, rows: int, dim: int, seed: int) -> np.ndarray:
    """(rows, dim) of +1.0 / -1.0: entry (a, b) is +1 when the low bit of xxh3_64(tag u8 | rep u32 | a u32 | b u32,
    seed) is 0."""
    out = np.empty((rows, dim), np.float64)
    pre = bytes([tag]) + rep.to_bytes(4, "little")
    for a in range(rows):
        pa = pre + a.to_bytes(4, "little")
        for b in range(dim):
            out[a, b] = -1.0 if xxhash.xxh3_64_intdigest(pa + b.to_bytes(4, "little"), seed=seed) & 1 else 1.0
    return out


_CACHE: dict = {}


def _tables(p: Params):
    t = _CACHE.get(p)
    if t is None:
        t = [(_signs(SIMHASH, r, p.k_sim, p.dim, p.seed), _signs(PROJECT, r, p.d_proj, p.dim, p.seed) if p.d_proj else None)
             for r in range(p.reps)]
        _CACHE[p] = t
    return t


def _seqdot(x64: np.ndarray, s: np.ndarray) -> np.ndarray:
    """(tokens, rows): each dot summed left to right over the coordinates in f64 (cumsum is sequential)."""
    if s.shape[0] == 0:
        return np.zeros((x64.shape[0], 0))
    return np.cumsum(x64[:, None, :] * s[None, :, :], axis=2)[:, :, -1]


def fde(tokens, p: Params, query: bool) -> np.ndarray:
    """The encoding of one multi-vector (n_tokens, dim) as float32 (p.out_dim,): rep r, then cluster c, then
    coordinate. A query sums its tokens' projections per cluster; a document averages them, and with fill_empty
    an empty cluster takes the projection of the token whose SimHash bits are nearest in Hamming distance."""
    t = np.ascontiguousarray(tokens, dtype=np.float32)
    if t.ndim != 2 or t.shape[1] != p.dim or t.shape[0] == 0:
        raise ValueError(f"tokens of shape {t.shape}: expected (n, {p.dim}) with n > 0")
    n, nb, blk = t.shape[0], 1 << p.k_sim, p.block
    x64 = t.astype(np.float64)
    out = np.zeros((p.reps, nb, blk), np.float32)
    for r, (g, s) in enumerate(_tables(p)):
        bits = _seqdot(x64, g) > 0  # (n, k_sim)
        cl = (bits.astype(np.int64) << np.arange(p.k_sim)).sum(axis=1) if p.k_sim else np.zeros(n, np.int64)
        proj = _seqdot(x64, s).astype(np.float32) if s is not None else t
        count = np.zeros(nb, np.int64)
        for i in range(n):  # token order, f32 adds: the sums are sequential
            out[r, cl[i]] += proj[i]
            count[cl[i]] += 1
        if query:
            continue
        for c in range(nb):
            if count[c]:
                out[r, c] = out[r, c] / np.float32(count[c])
            elif p.fill_empty:
                ham = [bin(int(cl[i]) ^ c).count("1") for i in range(n)]
                out[r, c] = proj[int(np.argmin(ham))]
    return out.reshape(-1)
