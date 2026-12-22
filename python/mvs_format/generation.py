"""A namespace's current generation (spec/format-v2.md A.3.1, A.3.4, A.4.5 and B.6), read independently of the
Rust library: this module shares no code with it, which is what makes it a second reader for conformance.

    gen = current(ns)              # None when the namespace has no chain entry
    gen.frontier                   # the highest commit folded in; the log above it is the tail
    gen.payloads()                 # {id: payload} of every live row, from the payload runs
    gen.vectors()                  # {id: {field: float32 vector}} from the id runs and the cluster objects' rerank rows
    gen.multi_field("colbert")     # a multi-vector field's MVS_MVF1 object, decoded (multivec.MultiField)
    gen.multi_vectors()            # {id: {field: float32 n_tokens x dim}}, the exact tokens of every multi-vector field

Every object is checked against the digest that names it before a byte of it is decoded: the chain entry's `meta`
ObjRef for meta.json, each run's ObjRef for the run, and each page's digest from its run's footer.
"""

from __future__ import annotations

import io
import json
import struct

import xxhash

from .wal import MvsError, undesc

TRAILER = 20  # u32 footer_len, u64 xxh3, 8-byte magic


def _xxh(b: bytes) -> int:
    return xxhash.xxh3_64_intdigest(b)


def fetch_obj(store, ref: dict) -> bytes:
    """An object through its ObjRef: the size and the xxh3-64 of every byte must match."""
    b = store.get(ref["key"])
    if len(b) != int(ref["size"]) or _xxh(b) != int(ref["xxh3"]):
        raise MvsError("DigestMismatch", f"{ref['key']}: size or xxh3 differs from the reference")
    return b


class _Cur:
    def __init__(self, b: bytes, at: int = 0):
        self.b, self.at = b, at

    def take(self, n: int) -> bytes:
        if self.at + n > len(self.b):
            raise MvsError("DigestMismatch", "truncated")
        x = self.b[self.at: self.at + n]
        self.at += n
        return x

    def u8(self) -> int:
        return self.take(1)[0]

    def u16(self) -> int:
        return struct.unpack("<H", self.take(2))[0]

    def u32(self) -> int:
        return struct.unpack("<I", self.take(4))[0]

    def u64(self) -> int:
        return struct.unpack("<Q", self.take(8))[0]

    def str16(self) -> str:
        n = self.u16()
        try:
            return self.take(n).decode("utf-8")
        except UnicodeDecodeError:
            raise MvsError("DigestMismatch", "invalid UTF-8 in a str16") from None


def read_run(b: bytes, magic: bytes):
    """A sorted run (B.6.1): yields (id, seq, kind, body bytes) for every row, every page checked."""
    if b[:8] != magic or b[-8:] != magic:
        raise MvsError("DigestMismatch", f"run magic is not {magic.decode()}")
    if struct.unpack_from("<I", b, 8)[0] != 1:
        raise MvsError("UnknownTag", f"{magic.decode()} version {struct.unpack_from('<I', b, 8)[0]}")
    end = len(b) - 8
    if _xxh(b[: end - 8]) != struct.unpack_from("<Q", b, end - 8)[0]:
        raise MvsError("DigestMismatch", f"{magic.decode()} trailer digest")
    flen = struct.unpack_from("<I", b, end - 12)[0]
    fstart = end - 12 - flen
    if fstart < 16:
        raise MvsError("DigestMismatch", "footer length runs past the header")
    f = _Cur(b[fstart: end - 12])
    pages = f.u32()
    if pages > flen // 26:
        raise MvsError("DigestMismatch", "page count above footer length / 26")
    table, prev = [], None
    for _ in range(pages):
        first, off, ln, rows, dig = f.str16(), f.u64(), f.u32(), f.u32(), f.u64()
        if prev is not None and first.encode() <= prev.encode():
            raise MvsError("DigestMismatch", "page first ids are not strictly increasing")
        prev = first
        table.append((off, ln, rows, dig))
    f.str16()  # last_id
    f.u64()    # rows
    f.u64()    # frontier
    if f.at != len(f.b):
        raise MvsError("DigestMismatch", "trailing bytes in a run footer")
    last = None
    for off, ln, rows, dig in table:
        page = b[off: off + ln]
        if len(page) != ln or _xxh(page) != dig:
            raise MvsError("DigestMismatch", f"page at {off}: digest")
        c = _Cur(page)
        n = c.u32()
        if n != rows:
            raise MvsError("DigestMismatch", f"page at {off}: {n} rows, footer says {rows}")
        for _ in range(n):
            rid = c.str16()
            if last is not None and rid.encode() <= last.encode():
                raise MvsError("DigestMismatch", "run ids are not strictly increasing")
            last = rid
            seq, kind = c.u64(), c.u8()
            yield rid, seq, kind, c
        if c.at != len(c.b):
            raise MvsError("DigestMismatch", f"page at {off}: trailing bytes")


def _zstd_json(b: bytes):
    import zstandard

    raw = zstandard.ZstdDecompressor().stream_reader(io.BytesIO(b), read_across_frames=True).read()
    return json.loads(raw)


class Generation:
    def __init__(self, store, prefix: str, entry: dict, meta: dict):
        self.store, self.prefix, self.entry, self.meta = store, prefix, entry, meta
        self.gen_id, self.frontier = meta["gen_id"], int(meta["frontier"])

    def vectors(self) -> dict[str, dict]:
        """{id: {field: vector}} for every live id (B.6.3): the id runs give each vector's address (field ordinal,
        partition, sub-cluster, row), the partition's cluster object holds it as f16 in its rerank row, and the id
        written in that row must be the id asked for. Vectors come back as float32 at f16 precision."""
        import numpy as np

        by_ord = {int(f["ordinal"]): (name, int(f["dim"])) for name, f in (self.meta.get("fields") or {}).items()}
        objs: dict[tuple[str, int], dict] = {}
        for key, size, dig in self.meta.get("blobs") or []:
            parts = key.split("/")
            if len(parts) >= 3 and parts[-3] == "rr" and parts[-1].endswith(".blk"):
                pid = int(parts[-1].split("-", 1)[0])
                objs[(_unescape(parts[-2]), pid)] = {"key": key, "size": size, "xxh3": dig}
        decided: dict[str, list | None] = {}
        for run in self.meta.get("id_runs") or []:
            b = fetch_obj(self.store, run["obj"])
            for rid, seq, kind, c in read_run(b, b"MVS_IDX1"):
                n = c.u16()
                addrs = [(c.u16(), c.u32(), c.u16(), c.u32()) for _ in range(n)]
                if rid in decided:
                    continue
                if kind == 0:
                    decided[rid] = addrs
                elif kind == 2:
                    if n:
                        raise MvsError("DigestMismatch", f"id tombstone {rid} carries {n} addresses")
                    decided[rid] = None
                else:
                    raise MvsError("UnknownTag", f"id row kind {kind}")
        cache: dict = {}
        out: dict[str, dict] = {}
        for rid, addrs in decided.items():
            if not addrs:
                continue
            vecs = {}
            for ordinal, pid, sub, row in addrs:
                if ordinal not in by_ord:
                    raise MvsError("DigestMismatch", f"{rid}: field ordinal {ordinal} isn't in meta.json")
                name, dim = by_ord[ordinal]
                if (name, pid) not in cache:
                    ref = objs.get((name, pid))
                    if ref is None:
                        raise MvsError("BlockMissing", f"{rid}: no cluster object for field {name} partition {pid}")
                    obj = fetch_obj(self.store, ref)
                    cache[(name, pid)] = (obj, _cluster_refs(obj))
                obj, refs = cache[(name, pid)]
                if sub >= len(refs) or row >= refs[sub][2]:
                    raise MvsError("DigestMismatch", f"{rid}: address ({pid}, {sub}, {row}) is outside its object")
                off, stride, _ = refs[sub]
                at = off + row * stride
                if stride < 2 * dim + 2:
                    raise MvsError("DigestMismatch", "rerank row shorter than 2*dim + 2")
                v = np.frombuffer(obj, dtype="<f2", count=dim, offset=at).astype(np.float32)
                ln = struct.unpack_from("<H", obj, at + 2 * dim)[0]
                if 2 * dim + 2 + ln > stride:
                    raise MvsError("DigestMismatch", f"{rid}: id runs past its rerank row")
                if obj[at + 2 * dim + 2: at + 2 * dim + 2 + ln].decode("utf-8") != rid:
                    raise MvsError("DigestMismatch", f"{rid}: the rerank row at its address holds another id")
                vecs[name] = v
            out[rid] = vecs
        return out

    def has_vectors(self) -> bool:
        return bool(self.meta.get("multi")) or any(int((f or {}).get("rows") or 0)
                                                   for f in (self.meta.get("fields") or {}).values())

    def multi_field(self, name: str):
        """Multi-vector field `name` (B.10): its MVS_MVF1 object through the record `multi.<name>`, or None when the
        generation has no such field."""
        from .multivec import MultiField

        ref = (self.meta.get("multi") or {}).get(name)
        return None if ref is None else MultiField(fetch_obj(self.store, ref["obj"]), ref)

    def multi_vectors(self) -> dict[str, dict]:
        """{id: {field: tokens}} for every multi-vector field, the exact float32 tokens (tok32), n_tokens x dim."""
        out: dict[str, dict] = {}
        for name in sorted(self.meta.get("multi") or {}):
            f = self.multi_field(name)
            for i in f.ids():
                out.setdefault(i, {})[name] = f.tokens(i)
        return out

    def payloads(self) -> dict[str, dict]:
        """Every live row's payload (B.6.2, B.6.4): runs newest first, the first kind 0 row or tombstone decides,
        patch rows from newer runs apply onto it."""
        decided: dict[str, dict | None] = {}
        patches: dict[str, list] = {}
        for run in self.meta.get("payload_runs") or []:
            b = fetch_obj(self.store, run["obj"])
            for rid, seq, kind, c in read_run(b, b"MVS_PST2"):
                ln = c.u32()
                body = c.take(ln)
                if rid in decided:
                    continue
                if kind == 0:
                    p = _zstd_json(body)
                    for set_, unset in reversed(patches.pop(rid, [])):
                        p = {**p, **set_}
                        for k in unset:
                            p.pop(k, None)
                    decided[rid] = p
                elif kind == 2:
                    if ln:
                        raise MvsError("DigestMismatch", f"tombstone {rid} carries {ln} bytes")
                    decided[rid] = None
                    patches.pop(rid, None)
                elif kind == 1:
                    q = _zstd_json(body)
                    patches.setdefault(rid, []).append((q.get("set") or {}, q.get("unset") or []) if isinstance(q, dict) and ("set" in q or "unset" in q) else (q, []))
                else:
                    raise MvsError("UnknownTag", f"payload row kind {kind}")
        return {k: v for k, v in decided.items() if v is not None}


def _unescape(seg: str) -> str:
    """field_segment (A.2.3 rule 2) back to the field name."""
    if seg.endswith("%00"):
        seg = seg[:-3]
    out, i, b = bytearray(), 0, seg.encode()
    while i < len(b):
        if b[i:i + 1] == b"%" and i + 2 < len(b) + 0:
            out.append(int(b[i + 1:i + 3], 16))
            i += 3
        else:
            out.append(b[i])
            i += 1
    return out.decode("utf-8")


def _cluster_refs(obj: bytes) -> list[tuple[int, int, int]]:
    """A cluster object's sub-clusters (B.3.3): [(rerank_off, row_bytes, n)] in sub-cluster order."""
    if obj[:8] != b"MVS_RRC2" or obj[-8:] != b"MVS_RRF2":
        raise MvsError("DigestMismatch", "cluster object magic")
    end = len(obj) - 8
    if _xxh(obj[: end - 8]) != struct.unpack_from("<Q", obj, end - 8)[0]:
        raise MvsError("DigestMismatch", "cluster object trailer digest")
    flen = struct.unpack_from("<I", obj, end - 12)[0]
    n_sub = struct.unpack_from("<I", obj, end - 16)[0]
    start = len(obj) - flen
    if flen != 64 * n_sub + 24 or start < 24 or n_sub != struct.unpack_from("<I", obj, 16)[0]:
        raise MvsError("DigestMismatch", "cluster object footer length or sub-cluster count")
    out = []
    for i in range(n_sub):
        r = start + 64 * i
        out.append((struct.unpack_from("<Q", obj, r + 40)[0], struct.unpack_from("<I", obj, r + 48)[0],
                    struct.unpack_from("<I", obj, r + 52)[0]))
    return out


def current(ns) -> Generation | None:
    """The generation the newest chain entry commits (A.4.5), checked against the entry's digest; None if no chain."""
    names = [(undesc(n), n) for n in ns.store.list(ns.prefix + "chain/")]
    names = [(s, n) for s, n in names if s is not None]
    if not names:
        return None
    seq, name = max(names)
    entry = json.loads(ns.store.get(f"{ns.prefix}chain/{name}"))
    if int(entry.get("seq", -1)) != seq:
        raise MvsError("DigestMismatch", f"chain entry {name} says seq {entry.get('seq')}")
    meta = json.loads(fetch_obj(ns.store, entry["meta"]))
    # A.3.1: 1 plain, 2 with ancestors, 3 with a multi-vector field, 4 with both; the format is exactly what the
    # generation holds.
    if meta.get("format") not in (1, 2, 3, 4):
        raise MvsError("UnknownTag", f"meta.json format {meta.get('format')}")
    if meta.get("format") != 1 + bool(meta.get("ancestors")) + 2 * bool(meta.get("multi")):
        raise MvsError("UnknownTag", "meta.json format disagrees with its ancestors and multi-vector fields")
    for k in ("gen_id", "frontier"):
        if str(meta.get(k)) != str(entry.get(k)):
            raise MvsError("DigestMismatch", f"meta.json {k} differs from its chain entry")
    if meta.get("namespace") not in (None, ns.id):
        raise MvsError("DigestMismatch", f"meta.json names namespace {meta.get('namespace')}")
    return Generation(ns.store, ns.prefix, entry, meta)
