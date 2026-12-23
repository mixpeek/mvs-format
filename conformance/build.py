"""Build the conformance corpus: namespaces every reader must read the same way, and files every reader must refuse.

    python conformance/build.py        # rewrites conformance/valid, conformance/invalid and conformance/cases.json

Sources:
- shard/: five commit objects the MVS shard's own encoder wrote (v2::write::frame::encode, with minipeek_check.rs),
  and commit-N.json, the ops the shard put in each. They cover dense, sparse and multi-vector upserts, a patch, a
  delete, a delete by filter, a namespace delete, and a body over 64 KiB stored as zstd.
- minipeek/: a namespace minipeek wrote (github.com/mixpeek/minipeek), copied as it was written.
- compacted/: those minipeek namespaces after the MVS shard's own compactor folded them (shard-rs test
  minipeek_compact.rs: MemStore, Compactor::run_once until idle, dump), checked by the shard's fsck and msf-read.

valid/<case>/ is a plane root (ns/<id>/...). Each case's expected.json lists, per commit, the live documents a
reader must hold after it (a count and the sha256 of the sorted ids), and the final documents in full: id, payload
and, per vector, its kind, shape and the sum of its values.
invalid/<case>/ is a plane root whose namespace must be refused with the error code cases.json names.
"""

from __future__ import annotations

import json
import shutil
import struct
import sys
import zlib
from pathlib import Path

import numpy as np
import xxhash

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parent / "python"))

import mvs  # noqa: E402
from mvs import wal  # noqa: E402
from mvs.namespace import Namespace, apply  # noqa: E402
from mvs.store import Store  # noqa: E402


def digest_doc(p: dict) -> dict:
    vecs = {}
    for n, v in sorted(p["vectors"].items()):
        if isinstance(v, dict):
            vecs[n] = {"kind": "sparse", "indices": [int(i) for i in v["indices"]], "sum": round(float(np.sum(v["values"])), 4)}
        else:
            a = np.asarray(v, np.float64)
            vecs[n] = {"kind": "multi" if a.ndim == 2 else "dense", "shape": list(a.shape), "sum": round(float(a.sum()), 4)}
    return {"payload": p["payload"], "vectors": vecs}


def expected(root: Path, ns: str) -> dict:
    n = Namespace(Store(root), ns)
    points: dict = {}
    out = {}
    for c in n.commits():
        for op in c["ops"]:
            apply(points, op)
        ids = sorted(points)
        out[str(c["commit"])] = {"documents": len(ids), "ids_sha256": __import__("hashlib").sha256("\n".join(ids).encode()).hexdigest()}
    h, ops = n.setsum()
    return {"namespace": ns, "commits": n.head(), "wal_setsum": h, "wal_ops": ops, "after_each_commit": out,
            "final_documents": {pid: digest_doc(p) for pid, p in sorted(points.items())}}


def resign(b: bytes) -> bytes:
    """Recompute the footer digest after a deliberate change, so the case tests the check after the digest."""
    end = len(b) - 16
    return b[:end] + struct.pack("<Q", xxhash.xxh3_64_intdigest(b[:end])) + b[-8:]


WHY_COMPACTED = {
    "ns_6d76663173": "multi-vector fields of 128 and 64 dimensions, written and compacted by the MVS shard (shard-rs "
                     "test mvs_format, ref-check 51119814342): a patch, an upsert of the other field with an empty "
                     "payload on a row holding both (the payload merges), and a delete, over two generations",
}


def main() -> None:
    for d in ("valid", "invalid"):
        shutil.rmtree(HERE / d, ignore_errors=True)
    cases: dict = {"valid": {}, "invalid": {}}

    # valid: the shard's own commits, as namespace shard_ops
    v = HERE / "valid" / "shard-ops"
    w = v / "ns" / "shard_ops" / "wal"
    w.mkdir(parents=True)
    (v / "ns" / "shard_ops" / "exists.json").write_text(json.dumps({"format": 1, "created_by": "mvs-shard (conformance)"}))
    for f in sorted((HERE / "shard").glob("*.wal")):
        shutil.copy(f, w / f.name)
    cases["valid"]["shard-ops"] = {"why": "commits written by the MVS shard's encoder: every op kind, all three vector "
                                          "kinds, a zstd body"}
    (v / "expected.json").write_text(json.dumps(expected(v, "shard_ops"), indent=1, sort_keys=True))

    # valid: a namespace minipeek wrote
    src = HERE / "minipeek"
    if src.is_dir():
        for nsdir in sorted((src / "ns").iterdir()):
            v = HERE / "valid" / f"minipeek-{nsdir.name}"
            shutil.copytree(nsdir, v / "ns" / nsdir.name)
            (v / "expected.json").write_text(json.dumps(expected(v, nsdir.name), indent=1, sort_keys=True))
            cases["valid"][v.name] = {"why": "a namespace minipeek wrote: documents with lineage, bucket objects, "
                                             "deletes and rewrites, as Mixpeek's payload shape"}

    # valid: minipeek namespaces compacted by the MVS shard's own compactor (a chain, a generation, its blobs)
    src = HERE / "compacted"
    if src.is_dir():
        for top in sorted(x for x in src.iterdir() if x.is_dir()):
            nsdir = top / "ns" / top.name
            v = HERE / "valid" / f"shard-compacted-{top.name}"
            shutil.copytree(nsdir, v / "ns" / top.name)
            e = expected(v, top.name)
            e["generation"] = True
            (v / "expected.json").write_text(json.dumps(e, indent=1, sort_keys=True))
            why = WHY_COMPACTED.get(top.name, "a minipeek namespace compacted by the MVS shard (Compactor::run_once "
                                               "until idle, then dumped)")
            cases["valid"][v.name] = {"why": why + ": its documents are the WAL's, and a generation reader must read "
                                                  "the same from chain/, gen/ and blobs/"}

    # invalid: each one change away from a valid namespace
    base = HERE / "valid" / "shard-ops" / "ns" / "shard_ops"
    first = sorted((base / "wal").glob("*.wal"))[-1]  # commit 1 sorts last (newest first)

    def case(name: str, code: str, why: str, edit):
        d = HERE / "invalid" / name / "ns" / "bad"
        shutil.copytree(base, d)
        edit(d / "wal")
        cases["invalid"][name] = {"expect": code, "why": why}

    def flip(at: int):
        def f(wd):
            p = wd / first.name
            b = bytearray(p.read_bytes())
            b[at] ^= 0x01
            p.write_bytes(bytes(b))
        return f

    case("digest", "DigestMismatch", "one body byte changed; the footer's xxh3-64 no longer matches", flip(70))
    case("magic", "DigestMismatch", "the leading magic is not MVS2WAL1", flip(0))

    def version(wd):
        p = wd / first.name
        b = bytearray(p.read_bytes())
        b[8:10] = struct.pack("<H", 2)
        p.write_bytes(resign(bytes(b)))
    case("version", "UnknownTag", "commit object version 2: a reader refuses a version it doesn't implement", version)

    def crc(wd):
        p = wd / first.name
        b = bytearray(p.read_bytes())
        b[68] ^= 0xFF  # the first frame's CRC field
        p.write_bytes(resign(bytes(b)))
    case("frame-crc", "DigestMismatch", "a frame's CRC-32 is wrong while the object digest is right", crc)

    def kind(wd):
        p = wd / first.name
        b = bytearray(p.read_bytes())
        ln = struct.unpack_from("<I", b, 64)[0] & 0x7FFFFFFF
        b[72] = 9  # the first frame's kind byte
        frame = bytes(b[72: 72 + ln])
        b[68:72] = struct.pack("<I", zlib.crc32(frame) & 0xFFFFFFFF)
        p.write_bytes(resign(bytes(b)))
    case("op-kind", "UnknownTag", "op kind 9: the vocabulary is closed at 1 to 5", kind)

    def gap(wd):
        (wd / wal.desc(2).__add__(".wal")).unlink()
    case("gap", "BlockMissing", "commit 2 is missing below commit 3: a hole is refused, never read as nothing", gap)

    def renamed(wd):
        a, b = wd / f"{wal.desc(1)}.wal", wd / f"{wal.desc(2)}.wal"
        x, y = a.read_bytes(), b.read_bytes()
        a.write_bytes(y)
        b.write_bytes(x)
    case("key-mismatch", "DigestMismatch", "commit 2's object under commit 1's key: the header's number must equal the key's", renamed)

    def trailing(wd):
        p = wd / first.name
        b = p.read_bytes()
        hdr = list(wal.HEADER.unpack_from(b))
        body = b[64:-16] + b"\x00\x00"
        hdr[8] = len(body)
        p.write_bytes(resign(wal.HEADER.pack(*hdr) + body + b"\x00" * 8 + wal.MAGIC))
    case("trailing-bytes", "DigestMismatch", "two bytes after the last frame", trailing)

    (HERE / "cases.json").write_text(json.dumps(cases, indent=1, sort_keys=True))
    print(f"{len(cases['valid'])} valid, {len(cases['invalid'])} invalid")


if __name__ == "__main__":
    main()
