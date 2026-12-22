"""The second reader of a generation's optional index objects: `rq4` code sections (spec B.4.6), keyword code copies,
numeric footer copies and numeric code columns (B.7.9). It shares no code with the Rust crate that writes them.

    problems = verify(ns)        # [] when every object checks out; each problem names the object

Every check is against bytes another part of the generation already pins:

- an `rq4` section must reproduce its cluster's f16 rerank rows: each rotated residual component lies within half a
  step of its level (plus f16 rounding), and the stored squared norm matches the row's;
- a keyword value's copy must name exactly the rows of that value's row set, and each copied code must equal the
  code at that row in its cluster's code section, byte for byte;
- a numeric code column's pages must follow the numeric postings' pages row for row, with the same codes;
- a footer copy must equal the footer its BlockRef names.

The rotation is rebuilt here from the spec's description (B.4.3) and checked against the spec's test vector.
"""

from __future__ import annotations

import struct

import numpy as np

from .generation import _Cur, _xxh, current, fetch_obj
from .wal import MvsError

U64 = (1 << 64) - 1
SEED = 0x6D76735F72727062
ROUNDS = 3


def _splitmix(st: int) -> tuple[int, int]:
    st = (st + 0x9E3779B97F4A7C15) & U64
    z = st
    z = ((z ^ (z >> 30)) * 0xBF58476D1CE4E5B9) & U64
    z = ((z ^ (z >> 27)) * 0x94D049BB133111EB) & U64
    return st, z ^ (z >> 31)


class Rotation:
    """`rabitq1pr`'s dimension-exact rotation (B.4.3): three rounds of signs, blocked Walsh-Hadamard and a
    permutation, for a dimension that is a multiple of 64."""

    def __init__(self, dim: int):
        if dim <= 0 or dim % 64:
            raise MvsError("UnknownTag", f"the rotation needs a dimension that is a multiple of 64, not {dim}")
        self.dim, self.block = dim, dim & -dim
        st = (SEED ^ (dim * 0x2545F4914F6CDD1D)) & U64
        self.signs, self.perms = [], []
        for _ in range(ROUNDS):
            s = np.empty(dim, np.float32)
            for i in range(dim):
                st, z = _splitmix(st)
                s[i] = 1.0 if z & 1 == 0 else -1.0
            p = list(range(dim))
            for i in range(dim - 1, 0, -1):
                st, z = _splitmix(st)
                j = z % (i + 1)
                p[i], p[j] = p[j], p[i]
            self.signs.append(s)
            self.perms.append(np.array(p))

    def apply(self, v: np.ndarray) -> np.ndarray:
        """Rotate rows: `v` is (n, dim) or (dim,)."""
        x = np.array(v, dtype=np.float32, ndmin=2)
        scale = np.float32(1.0 / np.sqrt(np.float32(self.block)))
        for s, p in zip(self.signs, self.perms):
            x = x * s
            x = x.reshape(x.shape[0], -1, self.block)
            h = 1
            while h < self.block:
                x = x.reshape(x.shape[0], x.shape[1], -1, 2, h)
                a, b = x[:, :, :, 0, :].copy(), x[:, :, :, 1, :].copy()
                x[:, :, :, 0, :], x[:, :, :, 1, :] = a + b, a - b
                h *= 2
            x = x.reshape(x.shape[0], self.dim) * scale
            y = np.empty_like(x)
            y[:, p] = x
            x = y
        return x if np.ndim(v) == 2 else x[0]


def _fold(v: np.ndarray) -> int:
    h = 0
    for f in np.asarray(v, dtype=np.float32):
        h = (((h << 5) | (h >> 59)) & U64) ^ int(np.float32(f).view(np.uint32))
    return h


def check_rotation() -> None:
    """The spec's test vector (B.4.3): e_0 at 64 dimensions folds to 0xfe63b87c8343d685."""
    e0 = np.zeros(64, np.float32)
    e0[0] = 1
    got = _fold(Rotation(64).apply(e0))
    if got != 0xFE63B87C8343D685:
        raise MvsError("DigestMismatch", f"the rotation's test vector folds to {got:#x}")


def parse_head(b: bytes) -> dict:
    """A version 4 head (B.2), 8-bit centroids: tags, objects, cluster entries and decoded centroids."""
    if b[:8] != b"MVS_RRH1" or _xxh(b[:-8]) != struct.unpack_from("<Q", b, len(b) - 8)[0]:
        raise MvsError("DigestMismatch", "head magic or digest")
    version, dim, metric, n_cl, n_obj, _nprobe, _frontier, bits = struct.unpack_from("<IIIIIIQI", b, 8)
    if version != 4 or bits != 8:
        raise MvsError("UnknownTag", f"head version {version} with {bits}-bit centroids is not read here")
    c = _Cur(b, 44)
    tags = {}
    for _ in range(c.u16()):
        k = c.str16()
        tags[k] = c.str16()
    objects = []
    for _ in range(n_obj):
        objects.append({"key": c.str16(), "src": c.str16(), "size": c.u64(), "xxh3": c.u64()})
    clusters = []
    for _ in range(n_cl):
        r = c.take(64)
        obj, code_off, code_len, ids_off, ids_len, sq_off, sq_len, rr_off, row_bytes, n, code_x = struct.unpack(
            "<IQIQIQIQIIQ", r)
        clusters.append(dict(object=obj, code_off=code_off, code_len=code_len, rerank_off=rr_off,
                             row_bytes=row_bytes, n=n, code_xxh3=code_x))
    cents = np.empty((n_cl, dim), np.float32)
    for i in range(n_cl):
        s = np.float32(struct.unpack("<f", c.take(4))[0])
        q = np.frombuffer(c.take(dim), dtype=np.int8).astype(np.float32)
        cents[i] = (q * s) / np.float32(127.0)  # B.2.7: multiply, then divide, in f32
    if c.at != len(b) - 8:
        raise MvsError("DigestMismatch", "trailing bytes in the head")
    return dict(dim=dim, metric=metric, tags=tags, objects=objects, clusters=clusters, centroids=cents)


def rq4_rows(sec: bytes, dim: int) -> dict:
    """An `rq4` section (B.4.6): lo, delta, squared norms and the (n, dim) levels."""
    n = struct.unpack_from("<I", sec, 0)[0]
    if 4 + n * (12 + dim // 2) != len(sec):
        raise MvsError("DigestMismatch", f"rq4 section of {len(sec)} bytes for {n} rows")
    f = np.frombuffer(sec, dtype="<f4", count=3 * n, offset=4)
    packed = np.frombuffer(sec, dtype=np.uint8, offset=4 + 12 * n).reshape(n, dim // 2)
    levels = np.empty((n, dim), np.float32)
    levels[:, 0::2], levels[:, 1::2] = packed & 0x0F, packed >> 4
    return dict(n=n, lo=f[:n], delta=f[n:2 * n], norms_sq=f[2 * n:], levels=levels, packed=packed)


def _row_codes(sec: bytes, codes: str, dim: int) -> list[bytes]:
    """Each row's code bytes in a section, as a copy or a column must reproduce them."""
    n = struct.unpack_from("<I", sec, 0)[0]
    if codes == "rq4":
        r = rq4_rows(sec, dim)
        return [struct.pack("<fff", r["lo"][i], r["delta"][i], r["norms_sq"][i]) + r["packed"][i].tobytes()
                for i in range(n)]
    if codes == "rabitq1pr":
        bpv = dim // 8
        bits, rest = 4, 4 + n * bpv
        return [sec[bits + i * bpv: bits + (i + 1) * bpv] + sec[rest + 4 * i: rest + 4 * i + 4]
                + sec[rest + 4 * n + 4 * i: rest + 4 * n + 4 * i + 4] for i in range(n)]
    bpv = max(8, 1 << (dim - 1).bit_length()) // 8
    return [sec[4 + i * bpv: 4 + (i + 1) * bpv] + sec[4 + n * bpv + 4 * i: 4 + n * bpv + 4 * i + 4] for i in range(n)]


def _section_codes(secs: list[bytes], codes: str, dim: int) -> list[list[bytes]]:
    """Each cluster's row codes, by head cluster: what copies and code columns are compared against."""
    return [_row_codes(s, codes, dim) for s in secs]


def _attr_dir(b: bytes) -> dict:
    """An `MVS_RRD1` directory: {value: (region_off, region_len, xxh3)}."""
    if b[:8] != b"MVS_RRD1" or _xxh(b[:-8]) != struct.unpack_from("<Q", b, len(b) - 8)[0]:
        raise MvsError("DigestMismatch", "keyword directory magic or digest")
    c = _Cur(b, 8)
    out = {}
    for _ in range(c.u32()):
        v = c.str16()
        _total, off, ln, _list_len, dig = c.u32(), c.u64(), c.u64(), c.u32(), c.u64()
        out[v] = (off, ln, dig)
    return out


def _num_pages(body: bytes, foot: bytes) -> list[list[tuple[float, int, int]]]:
    """Every page of an `MVS_RRN1` column, through its footer: [(value, cluster, row)] a page."""
    c = _Cur(foot)
    pages = []
    for _ in range(c.u32()):
        _first, _last = struct.unpack("<dd", c.take(16))
        off, ln, n, dig = c.u64(), c.u32(), c.u32(), c.u64()
        page = body[off: off + ln]
        if _xxh(page) != dig or struct.unpack_from("<I", page, 0)[0] != n:
            raise MvsError("DigestMismatch", f"numeric page at {off}")
        pages.append([struct.unpack_from("<dII", page, 4 + 16 * i) for i in range(n)])
    return pages


def verify(ns) -> list[str]:
    """Check every optional index object of the current generation; the problems found."""
    g = current(ns)
    if g is None:
        return []
    check_rotation()
    store, meta, problems = ns.store, g.meta, []
    for fname, fm in (meta.get("fields") or {}).items():
        head = parse_head(fetch_obj(store, fm["head"]))
        dim, codes = head["dim"], head["tags"].get("codes", "rabitq1")
        rot = Rotation(dim) if codes in ("rq4", "rabitq1pr") else None
        objs = [fetch_obj(store, o) for o in head["objects"]]
        secs = []
        for ci, cl in enumerate(head["clusters"]):
            sec = objs[cl["object"]][cl["code_off"]: cl["code_off"] + cl["code_len"]]
            if _xxh(sec) != cl["code_xxh3"]:
                problems.append(f"{fname}: code section {ci} digest")
            secs.append(sec)
            if codes != "rq4":
                continue
            r = rq4_rows(sec, dim)
            if r["n"] != cl["n"]:
                problems.append(f"{fname}: rq4 section {ci} holds {r['n']} rows, the cluster {cl['n']}")
                continue
            o = objs[cl["object"]]
            x = np.stack([np.frombuffer(o, dtype="<f2", count=dim, offset=cl["rerank_off"] + i * cl["row_bytes"])
                          for i in range(cl["n"])]).astype(np.float32)
            y = rot.apply(x - head["centroids"][ci])
            yhat = r["lo"][:, None] + r["delta"][:, None] * r["levels"]
            slack = r["delta"][:, None] / 2 + 2e-3 * (1 + np.abs(x).max(axis=1, keepdims=True))
            if (np.abs(y - yhat) > slack).any():
                problems.append(f"{fname}: rq4 section {ci} does not reproduce its rerank rows")
            if not np.allclose(r["norms_sq"], (x * x).sum(axis=1), rtol=1e-2, atol=1e-4):
                problems.append(f"{fname}: rq4 section {ci} norms differ from its rerank rows")
        row_codes = _section_codes(secs, codes, dim)

        for attr, pref in (meta.get("postings") or {}).items():
            part = (pref.get("parts") or {}).get(fname)
            if not part:
                continue
            body = fetch_obj(store, part["body"])
            cp = part.get("copies")
            if part["kind"] == "numeric":
                ft = part["footer"]
                foot = body[ft["off"]: ft["off"] + ft["len"]]
                seg_f, seg_a = part["body"]["key"].split("/rr/", 1)[1].split("/num/")
                fkey = f"{ns.prefix}gen/{meta['gen_id']}/rr/{seg_f}/num/{seg_a.rsplit('-g-', 1)[0]}.foot"
                if store.exists(fkey) and store.get(fkey) != foot:  # optional: absent is fine
                    problems.append(f"{attr}: footer copy differs from the footer")
                if not cp:
                    continue
                pages = _num_pages(body, foot)
                d, qb = fetch_obj(store, cp["dir"]), fetch_obj(store, cp["body"])
                if _xxh(d[:-8]) != struct.unpack_from("<Q", d, len(d) - 8)[0]:
                    problems.append(f"{attr}: code column directory digest")
                    continue
                n = struct.unpack_from("<I", d, 0)[0]
                if n != len(pages):
                    problems.append(f"{attr}: code column has {n} pages, the postings {len(pages)}")
                    continue
                for i, entries in enumerate(pages):
                    off, ln, dig = struct.unpack_from("<QIQ", d, 4 + 20 * i)
                    sec = qb[off: off + ln]
                    if _xxh(sec) != dig:
                        problems.append(f"{attr}: code column page {i} digest")
                        continue
                    got = _row_codes(sec, codes, dim)
                    want = [row_codes[c][r] for _, c, r in entries]
                    if got != want:
                        problems.append(f"{attr}: code column page {i} differs from the code sections")
            elif part["kind"] == "keyword" and cp:
                kdir = _attr_dir(fetch_obj(store, part["dir"]))
                qdir = _attr_dir(fetch_obj(store, cp["dir"]))
                qb = fetch_obj(store, cp["body"])
                for value, (off, ln, dig) in qdir.items():
                    reg = qb[off: off + ln]
                    if _xxh(reg) != dig:
                        problems.append(f"{attr}={value}: code copy digest")
                        continue
                    n = struct.unpack_from("<I", reg, 0)[0]
                    ords = list(struct.unpack_from(f"<{n}Q", reg, 4))
                    so, sl, sd = kdir.get(value, (0, 0, 0))
                    rs = body[so: so + sl]
                    if value not in kdir or _xxh(rs) != sd:
                        problems.append(f"{attr}={value}: copied, but no row set to compare with")
                        continue
                    m = struct.unpack_from("<Q", rs, 0)[0]
                    if ords != list(struct.unpack_from(f"<{m}Q", rs, 8)):
                        problems.append(f"{attr}={value}: copy names other rows than the row set")
                        continue
                    got = _row_codes(reg[4 + 8 * n:], codes, dim)
                    want = [row_codes[o >> 32][o & 0xFFFFFFFF] for o in ords]
                    if got != want:
                        problems.append(f"{attr}={value}: copied codes differ from the code sections")
    for fname, ref in (meta.get("multi") or {}).items():
        problems += _verify_multi(store, fname, ref)
    return problems


def _verify_multi(store, fname: str, ref: dict) -> list[str]:
    """A multi-vector field (B.10): the object decodes with every digest, its counts are the record's, and each
    document's tok8 rows are what its exact tokens encode to."""
    from .multivec import MultiField, encode_rows

    try:
        f = MultiField(fetch_obj(store, ref["obj"]), ref)
    except MvsError as e:
        return [f"{fname}: {e}"]
    problems = []
    tokens = sum(d["n_tokens"] for d in f.docs)
    floats = sum(d["n_tokens"] * d["dim"] for d in f.docs)
    if (int(ref["tokens"]), int(ref["floats"])) != (tokens, floats):
        problems.append(f"{fname}: the record says {ref['tokens']} tokens and {ref['floats']} floats, the object "
                        f"holds {tokens} and {floats}")
    for i in f.ids():
        if encode_rows(f.tokens(i))[0] != f.rows8(i):
            problems.append(f"{fname}: {i}: tok8 rows are not what its tok32 rows encode to")
    return problems
