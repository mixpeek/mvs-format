"""A namespace read at one commit, and a writer that appends commits.

    import mvs
    plane = mvs.open("s3://bucket/mvs")          # or a local directory holding ns/<id>/
    ns = plane.namespace("ns_8b38669332")         # or plane.namespace() when there is only one
    ns.head()                                     # the newest commit number
    docs = ns.documents()                         # {id: {"payload": {...}, "vectors": {...}}} at the head
    old = ns.documents(at=3)                      # as of commit 3

A namespace is its current generation plus the WAL commits past that generation's frontier (spec A.1, A.4.5). A
namespace with no generation yet is its log alone. A compacted one is read from its generation (generation.py:
meta.json through the chain entry's digest, then the payload runs) and the log above the frontier.
"""

from __future__ import annotations

import json
import secrets
from typing import Iterator

from . import qfilter, wal
from .store import Store
from .wal import MvsError, desc, undesc


class Plane:
    def __init__(self, root):
        self.store = Store(root)

    def namespaces(self) -> list[str]:
        return [n for n in self.store.list("ns/") if self.store.exists(f"ns/{n}/exists.json") or self.store.list(f"ns/{n}/wal/")]

    def namespace(self, ns: str | None = None) -> "Namespace":
        ns = ns or getattr(self, "_only", None)
        if ns is None:
            ids = self.namespaces()
            if len(ids) != 1:
                raise MvsError("NotFound", f"{self.store.uri} holds {len(ids)} namespaces ({', '.join(ids) or 'none'}); name one")
            ns = ids[0]
        # One namespace is checked by its own keys, so a plane holding thousands of namespaces (Mixpeek's) costs
        # nothing extra.
        p = f"ns/{ns}/"
        if not (self.store.exists(p + "exists.json") or self.store.list(p + "wal/") or self.store.list(p + "chain/")):
            raise MvsError("NotFound", f"no namespace {ns} under {self.store.uri}/ns/")
        return Namespace(self.store, ns)

    def writer(self, ns: str, created_by: str = "mvs-format") -> "Writer":
        return Writer(self.store, ns, created_by)


def open(root) -> Plane:  # noqa: A001 - the package's entry point reads as mvs.open
    """A plane root: a local directory or an fsspec URI holding ns/<id>/. A namespace prefix (ns/<id>) opens its plane."""
    s = str(root).rstrip("/")
    parent, _, leaf = s.rpartition("/")
    if parent.endswith("/ns") or parent == "ns":
        p = Plane(parent[: -len("/ns")] if parent.endswith("/ns") else ".")
        p._only = leaf
        return p
    return Plane(s)


class Namespace:
    def __init__(self, store: Store, ns: str):
        self.store, self.id = store, ns
        self.prefix = f"ns/{ns}/"

    def has_generation(self) -> bool:
        return any(undesc(n) is not None for n in self.store.list(self.prefix + "chain/"))

    def commit_numbers(self) -> list[int]:
        return sorted(n for n in (undesc(x) for x in self.store.list(self.prefix + "wal/") if x.endswith(".wal")) if n is not None)

    def head(self) -> int:
        nums = self.commit_numbers()
        return nums[-1] if nums else 0

    def commits(self, after: int = 0, upto: int | None = None) -> Iterator[dict]:
        """Commits above `after` (and at most `upto`), oldest first. A gap is refused (A.4.3 step 3)."""
        nums = [n for n in self.commit_numbers() if n > after and (upto is None or n <= upto)]
        for want, n in enumerate(nums, start=after + 1):
            if n != want:
                raise MvsError("BlockMissing", f"namespace {self.id}: commit {want} is missing below {n}")
            yield wal.decode_commit(self.store.get(f"{self.prefix}wal/{desc(n)}.wal"), expect=n)

    def setsum(self, upto: int | None = None) -> tuple[str, int]:
        """The WAL's running setsum through commit `upto` (A.5.2): (64 hex, ops). Two readers that agree on it agree on
        every op of every commit, byte for byte."""
        s = wal.Setsum()
        nums = [n for n in self.commit_numbers() if upto is None or n <= upto]
        for want, n in enumerate(nums, start=1):
            if n != want:
                raise MvsError("BlockMissing", f"namespace {self.id}: commit {want} is missing below {n}")
            frames: list = []
            wal.decode_commit(self.store.get(f"{self.prefix}wal/{desc(n)}.wal"), expect=n, frames=frames)
            for f in frames:
                s.add_frame(f)
        return s.hex(), s.ops

    def documents(self, at: int | None = None, vectors: bool = True) -> dict[str, dict]:
        """Every live point at commit `at` (default: the head): the current generation's rows, then the commits
        above its frontier (A.4.5). `vectors=False` skips decoding vectors."""
        if not self.store.exists(self.prefix + "exists.json") and not self.commit_numbers() and not self.has_generation():
            raise MvsError("NotFound", f"no namespace {self.id}")
        from . import generation

        gen = generation.current(self)
        if gen is not None and at is not None and at < gen.frontier:
            # the log below a generation may not hold everything the generation does (a converter's base holds rows
            # that were never commits), so an older commit is not rebuilt from the log alone
            raise MvsError("BlockMissing", f"commit {at} is below the current generation's frontier {gen.frontier}")
        if gen is None:
            points: dict[str, dict] = {}
            for c in self.commits(upto=at):
                for op in c["ops"]:
                    apply(points, op)
            return points
        vecs = gen.vectors() if vectors and gen.has_vectors() else {}
        if vectors:
            for pid, mv in gen.multi_vectors().items():
                vecs.setdefault(pid, {}).update(mv)
        points = {pid: {"payload": p, "vectors": dict(vecs.get(pid) or {})} for pid, p in gen.payloads().items()}
        for c in self.commits(after=gen.frontier, upto=at):
            for op in c["ops"]:
                apply(points, op)
        return points


def apply(points: dict[str, dict], op: tuple) -> None:
    """Fold one op, as the shard's `v2/write/apply.rs` does. An upsert merges into the stored row: payload
    `{**old, **new}` when both are objects (else the new payload), vectors by name. A patch sets and unsets paths."""
    k = op[0]
    if k == "upsert":
        prev = points.get(op[1])
        vecs = {**(prev["vectors"] if prev else {}), **op[2]}
        old, new = (prev["payload"] if prev else None), op[3]
        payload = {**old, **new} if isinstance(old, dict) and isinstance(new, dict) else new
        points[op[1]] = {"payload": payload, "vectors": vecs}
    elif k == "patch":
        # top-level keys, set then removed; a patch on an absent row or a non-object payload does nothing
        r = points.get(op[1])
        if r is not None and isinstance(r["payload"], dict):
            p = json.loads(json.dumps(r["payload"]))
            for key, v in op[2].items():
                p[key] = v
            for key in op[3]:
                p.pop(key, None)
            r["payload"] = p
    elif k == "delete":
        points.pop(op[1], None)
    elif k == "delete_by_filter":
        for pid in [i for i, r in points.items() if matches(r["payload"], op[1])]:
            del points[pid]
    elif k == "delete_namespace":
        points.clear()



def _get(d, path: str):
    for p in path.split("."):
        if not isinstance(d, dict) or p not in d:
            return None
        d = d[p]
    return d


OPS = {"eq": lambda a, b: a == b, "ne": lambda a, b: a != b, "gt": lambda a, b: a is not None and a > b,
       "gte": lambda a, b: a is not None and a >= b, "lt": lambda a, b: a is not None and a < b,
       "lte": lambda a, b: a is not None and a <= b, "in": lambda a, b: a in b, "nin": lambda a, b: a not in b,
       "exists": lambda a, b: (a is not None) == bool(b)}


def matches(doc: dict, f) -> bool:
    """The filter forms a delete-by-filter carries: the shard's must/must_not/should groups (mvs.qfilter), and the API's
    AND/OR/NOT, {field, operator, value}, {field, match: {value}}.
    Anything else is refused (UnknownTag) rather than guessed."""
    if not f:
        return True
    if qfilter.is_shard_filter(f):
        return qfilter.matches(doc, f)
    if isinstance(f, list):
        return all(matches(doc, x) for x in f)
    if "AND" in f:
        return all(matches(doc, x) for x in f["AND"])
    if "OR" in f:
        return any(matches(doc, x) for x in f["OR"])
    if "NOT" in f:
        return not matches(doc, f["NOT"])
    if "field" in f and "match" in f:
        return _get(doc, f["field"]) == (f["match"] or {}).get("value")
    if "field" in f:
        op = f.get("operator", "eq")
        if op not in OPS:
            raise MvsError("UnknownTag", f"filter operator {op!r}")
        try:
            return OPS[op](_get(doc, f["field"]), f.get("value"))
        except TypeError:
            return False
    raise MvsError("UnknownTag", f"filter form {sorted(f)}")


class Writer:
    """Appends commits to a namespace in a local directory, create-only, numbered densely from 1 (A.4.2)."""

    def __init__(self, store: Store, ns: str, created_by: str = "mvs-format"):
        if not (1 <= len(ns) <= 128 and all(c.isascii() and (c.isalnum() or c in "_-") for c in ns)):
            raise MvsError("Invalid", f"namespace id {ns!r} is outside [A-Za-z0-9_-]{{1,128}} (A.2.3)")
        self.store, self.id, self.ops = store, ns, []
        self.uid = secrets.token_bytes(16)
        store.put_if_absent(f"ns/{ns}/exists.json", json.dumps({"format": 1, "created_by": created_by}).encode())

    def upsert(self, id: str, payload: dict, vectors: dict | None = None) -> "Writer":
        self.ops.append(("upsert", str(id), dict(vectors or {}), payload))
        return self

    def patch(self, id: str, set: dict, unset: list[str] = ()) -> "Writer":
        self.ops.append(("patch", str(id), set, list(unset)))
        return self

    def delete(self, id: str) -> "Writer":
        self.ops.append(("delete", str(id)))
        return self

    def commit(self) -> int:
        """Write the queued ops as one commit; returns its number."""
        if not self.ops:
            return Namespace(self.store, self.id).head()
        ops, self.ops = self.ops, []
        for _ in range(64):
            n = Namespace(self.store, self.id).head() + 1
            if self.store.put_if_absent(f"ns/{self.id}/wal/{desc(n)}.wal", wal.encode_commit(n, ops, self.uid)):
                return n
        raise MvsError("Fenced", f"namespace {self.id}: could not claim a commit number")
