"""Multi-vector (late interaction) fields: the `MVS_MVF1` object (spec/format-v2.md B.10) and MaxSim.

    from mvs_format import multivec
    obj, sections = multivec.encode([("a", tokens_a), ("b", tokens_b)])   # documents sorted by id
    ref = multivec.multi_ref(key, obj, sections)                          # meta.json's record, multi.<field>
    field = multivec.MultiField(obj, ref)                                 # decoded, every digest checked
    field.tokens("a")                                                     # the exact float32 tokens, n_tokens x dim
    field.search(query_tokens, k=10)                                      # [(id, score)], scored as the shard does
    multivec.maxsim(query_tokens, doc_tokens)                             # sum over query tokens of the best cosine

The bytes are the shard's, and so are the scores: `maxsim` and `maxsim_rows8` do the shard's float32 arithmetic in the
shard's order (eight lanes, summed left to right, no fused multiply-add), so they return its scores bit for bit.
conformance/mvf1/ holds an object and scores the shard's own code wrote, and tests/test_multivec.py checks both.
"""

from __future__ import annotations

import struct

import numpy as np
import xxhash

from .wal import MvsError

MAGIC = b"MVS_MVF1"
VERSION = 1
HEADER = 24
_F32 = np.float32


def _xxh(b) -> int:
    return xxhash.xxh3_64_intdigest(bytes(b))


def row8_bytes(dim: int) -> int:
    """One tok8 row: f32 amax, then dim int8."""
    return 4 + dim


def row32_bytes(dim: int) -> int:
    """One tok32 row: dim f32."""
    return 4 * dim


def _tokens(tokens) -> np.ndarray:
    t = np.asarray(tokens, dtype=_F32)
    if t.ndim != 2 or t.shape[0] == 0 or t.shape[1] == 0:
        raise MvsError("Invalid", f"a multi-vector is n_tokens x dim with both above 0, not shape {t.shape}")
    return t


def encode_rows(tokens) -> tuple[bytes, bytes]:
    """(tok8, tok32) rows of one document's tokens. tok8: per token its largest absolute value `amax` as f32, then
    each value as int8 `round(x / amax * 127)`, halves away from zero, clamped to +-127, 0 when amax is 0."""
    t = _tokens(tokens)
    amax = np.fmax.reduce(np.abs(t), axis=1, initial=_F32(0)).astype(_F32)  # f32::max skips NaN, as fmax does
    with np.errstate(divide="ignore", invalid="ignore"):
        v = (t / amax[:, None]) * _F32(127)                                 # float32, in the shard's order
    v = v.astype(np.float64)                                                 # exact; rounding below is then exact too
    q = np.sign(v) * np.floor(np.abs(v) + 0.5)
    q = np.nan_to_num(np.clip(q, -127, 127), nan=0.0)                        # Rust's `as i8` makes NaN 0
    q = np.where((amax > 0)[:, None], q, 0).astype(np.int8)
    rows = np.empty((t.shape[0], row8_bytes(t.shape[1])), dtype=np.uint8)
    rows[:, :4] = amax.astype("<f4").view(np.uint8).reshape(-1, 4)
    rows[:, 4:] = q.view(np.uint8)
    return rows.tobytes(), t.astype("<f4").tobytes()


def encode(docs) -> tuple[bytes, dict]:
    """One field's object from [(id, tokens)] sorted by id bytes with no repeats. Returns (bytes, sections), sections
    being {"dir", "tok8", "tok32": (offset, length, xxh3), "docs", "tokens", "floats"}."""
    docs = [(str(i), _tokens(t)) for i, t in docs]
    ids = [i.encode() for i, _ in docs]
    if any(a >= b for a, b in zip(ids, ids[1:])):
        raise MvsError("Invalid", "multi-vector documents must be sorted by id with no repeats")
    d, t8, t32 = bytearray(), bytearray(), bytearray()
    tokens = floats = 0
    for (i, t), raw in zip(docs, ids):
        if len(raw) > 0xFFFF:
            raise MvsError("Invalid", f"id of {len(raw)} bytes")
        r8, r32 = encode_rows(t)
        n, dim = t.shape
        d += struct.pack("<H", len(raw)) + raw + struct.pack("<IIQQQ", dim, n, len(t8), len(t32), _xxh(r32))
        t8 += r8
        t32 += r32
        tokens += n
        floats += n * dim
    for what, n in (("directory", len(d)), ("tok8", len(t8)), ("tok32", len(t32))):
        if n > 0xFFFFFFFF:
            raise MvsError("Invalid", f"a multi-vector field's {what} section of {n} bytes passes a block's 4 GiB")
    out = MAGIC + struct.pack("<IIQ", VERSION, 0, len(docs)) + bytes(d) + bytes(t8) + bytes(t32)
    a, b, c = HEADER, HEADER + len(d), HEADER + len(d) + len(t8)
    sec = lambda s, e: (s, e - s, _xxh(out[s:e]))  # noqa: E731
    return out, {"dir": sec(a, b), "tok8": sec(b, c), "tok32": sec(c, len(out)), "docs": len(docs),
                 "tokens": tokens, "floats": floats}


def multi_ref(key: str, obj: bytes, sections: dict) -> dict:
    """The record a generation's meta.json keeps for the field (`multi.<field>`, A.3.1)."""
    block = lambda s: {"key": key, "off": s[0], "len": s[1], "xxh3": s[2]}  # noqa: E731
    return {"obj": {"key": key, "size": len(obj), "xxh3": _xxh(obj)}, "docs": sections["docs"],
            "tokens": sections["tokens"], "floats": sections["floats"], "dir": block(sections["dir"]),
            "tok8": block(sections["tok8"]), "tok32": block(sections["tok32"])}


def decode_header(b: bytes) -> int:
    """The header's document count, checked."""
    if len(b) < HEADER:
        raise MvsError("DigestMismatch", "MVS_MVF1 header truncated")
    if b[:8] != MAGIC:
        raise MvsError("DigestMismatch", "not an MVS_MVF1 object")
    v = struct.unpack_from("<I", b, 8)[0]
    if v != VERSION:
        raise MvsError("UnknownTag", f"MVS_MVF1 version {v}, this reader reads {VERSION}")
    return struct.unpack_from("<Q", b, 16)[0]


def decode_dir(b: bytes, docs: int, len8: int, len32: int) -> list[dict]:
    """The directory: [{id, dim, n_tokens, off8, off32, xxh3_32}], checked to be sorted by id, packed in order, and to
    cover sections of exactly len8 and len32 bytes."""
    out, at, want8, want32, prev = [], 0, 0, 0, None

    def take(n):
        nonlocal at
        if at + n > len(b):
            raise MvsError("DigestMismatch", "MVS_MVF1 directory truncated")
        at += n
        return b[at - n: at]

    for _ in range(docs):
        raw = take(struct.unpack("<H", take(2))[0])
        try:
            i = raw.decode("utf-8")
        except UnicodeDecodeError:
            raise MvsError("DigestMismatch", "MVS_MVF1 document id is not UTF-8") from None
        dim, n, off8, off32, x = struct.unpack("<IIQQQ", take(32))
        if not (dim > 0 and n > 0 and off8 == want8 and off32 == want32):
            raise MvsError("DigestMismatch", f"MVS_MVF1 directory entry {i} is not packed in order")
        if prev is not None and not prev < raw:
            raise MvsError("DigestMismatch", f"MVS_MVF1 directory not sorted at {i}")
        prev = raw
        want8 += n * row8_bytes(dim)
        want32 += n * row32_bytes(dim)
        out.append({"id": i, "dim": dim, "n_tokens": n, "off8": off8, "off32": off32, "xxh3_32": x})
    if at != len(b):
        raise MvsError("DigestMismatch", f"MVS_MVF1 directory has {len(b) - at} trailing bytes")
    if (want8, want32) != (len8, len32):
        raise MvsError("DigestMismatch", f"MVS_MVF1 directory covers {want8} and {want32} bytes, the sections hold "
                                         f"{len8} and {len32}")
    return out


class MultiField:
    """One multi-vector field of a generation: its object decoded through the record meta.json keeps for it, every
    section and every document's tok32 rows checked against their xxh3."""

    def __init__(self, obj: bytes, ref: dict):
        n = decode_header(obj)
        if n != int(ref["docs"]):
            raise MvsError("DigestMismatch", f"MVS_MVF1 holds {n} documents, meta names {ref['docs']}")

        def section(what):
            r = ref[what]
            off, ln = int(r["off"]), int(r["len"])
            if off + ln > len(obj):
                raise MvsError("DigestMismatch", f"MVS_MVF1 {what} section past the object")
            s = obj[off: off + ln]
            if _xxh(s) != int(r["xxh3"]):
                raise MvsError("DigestMismatch", f"MVS_MVF1 {what} section does not match its xxh3")
            return s

        self.tok8, self.tok32 = section("tok8"), section("tok32")
        self.docs = decode_dir(section("dir"), n, len(self.tok8), len(self.tok32))
        self._by_id = {d["id"]: d for d in self.docs}
        for d in self.docs:
            if _xxh(self._rows32(d)) != d["xxh3_32"]:
                raise MvsError("DigestMismatch", f"MVS_MVF1 document {d['id']}: tok32 rows do not match their xxh3")

    def _rows32(self, d) -> bytes:
        return self.tok32[d["off32"]: d["off32"] + d["n_tokens"] * row32_bytes(d["dim"])]

    def ids(self) -> list[str]:
        return [d["id"] for d in self.docs]

    def get(self, id: str) -> dict | None:
        return self._by_id.get(id)

    def tokens(self, id: str) -> np.ndarray:
        """The exact tokens, float32, n_tokens x dim."""
        d = self._by_id[id]
        return np.frombuffer(self._rows32(d), dtype="<f4").reshape(d["n_tokens"], d["dim"]).astype(_F32)

    def rows8(self, id: str) -> bytes:
        d = self._by_id[id]
        return self.tok8[d["off8"]: d["off8"] + d["n_tokens"] * row8_bytes(d["dim"])]

    def search(self, query, k: int = 10, ids=None) -> list[tuple[str, float]]:
        """Exhaustive MaxSim over the tok8 rows, as the shard scores a generation's rows: best first, ties by id. A
        document whose dimension differs from the query's is refused, as the shard refuses it."""
        q = _tokens(query)
        hits = []
        for d in self.docs:
            if ids is not None and d["id"] not in ids:
                continue
            hits.append((d["id"], maxsim_rows8(q, self.rows8(d["id"]), d["dim"])))
        return rank(hits, k)


def rank(hits, k: int) -> list:
    """Score descending, then id bytes ascending (the shard's order for results keyed by id)."""
    return sorted(hits, key=lambda h: (-h[1], h[0].encode()))[:k]


def _dots(q: np.ndarray, d: np.ndarray) -> np.ndarray:
    """dot(q_i, d_j) for every pair, as the shard's dot_product computes it in float32: eight lane sums over whole
    chunks of eight, the lanes added left to right, then the remaining components one at a time."""
    dim = q.shape[1]
    chunks = dim // 8
    s = np.zeros((q.shape[0], d.shape[0]), _F32)
    if chunks:
        lanes = np.zeros((q.shape[0], d.shape[0], 8), _F32)
        for c in range(chunks):
            lanes = lanes + q[:, None, c * 8:(c + 1) * 8] * d[None, :, c * 8:(c + 1) * 8]
        s = lanes[..., 0]
        for j in range(1, 8):
            s = s + lanes[..., j]
    for j in range(chunks * 8, dim):
        s = s + q[:, None, j] * d[None, :, j]
    return s


def _norms(t: np.ndarray) -> np.ndarray:
    return np.sqrt(np.diagonal(_dots(t, t)).astype(_F32))


def _maxsim(q: np.ndarray, d: np.ndarray) -> float:
    dots = _dots(q, d)
    denom = _norms(q)[:, None] * _norms(d)[None, :]
    with np.errstate(divide="ignore", invalid="ignore"):
        cos = np.where(denom == 0, _F32(0), dots / denom).astype(_F32)
    cos = np.where(np.isnan(cos), -np.inf, cos)
    total = _F32(0)
    for best in cos.max(axis=1):
        if best > -np.inf:
            total = _F32(total + best)
    return float(total)


def maxsim(query, doc) -> float:
    """Late-interaction score: the sum over query tokens of the best cosine against any document token (0 for a zero
    token). This is how the shard scores a row still in the log."""
    q, d = _tokens(query), _tokens(doc)
    if q.shape[1] != d.shape[1]:
        raise MvsError("Invalid", f"query tokens have {q.shape[1]} dimensions, the document {d.shape[1]}")
    return _maxsim(q, d)


def maxsim_rows8(query, rows8: bytes, dim: int) -> float:
    """MaxSim against tok8 rows: each row's int8 values stand for the token (cosine does not see the row's amax). This
    is how the shard scores a row in a generation."""
    q = _tokens(query)
    if q.shape[1] != dim:
        raise MvsError("Invalid", f"query tokens have {q.shape[1]} dimensions, the document {dim}")
    r = np.frombuffer(rows8, dtype=np.uint8).reshape(-1, row8_bytes(dim))
    return _maxsim(q, r[:, 4:].view(np.int8).astype(_F32))
