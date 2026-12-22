"""The filter a delete-by-filter op carries when the MVS shard wrote it: groups of `must`, `must_not` and `should`
conditions, each `{"key" | "field": path, <predicate>}` or a nested group.

This is the grammar the shard's fold evaluates (its `matches_filter`), ported for the predicates WAL commits carry:
`match` (`value`, `any`, `except`), `range` (numeric, or lexicographic between strings), `is_null`, `exists`,
`match_text`, and the `{"filter": group}` wrapper. A predicate outside that set is refused (UnknownTag) rather than
guessed, since a wrong answer here deletes or keeps the wrong documents.

Values compare as the shard compares them: equal JSON, or equal as numbers when both read as one (a numeric string
reads as its number), or equal as booleans ("true" and "false" read as booleans).
"""

from __future__ import annotations

from .wal import MvsError

GROUP = ("must", "must_not", "should")
UNSUPPORTED = ("match_prefix", "match_suffix", "match_words", "geo_radius", "geo_bounding_box", "geo_polygon",
               "starts_with", "ends_with", "regex")


def is_shard_filter(f) -> bool:
    return isinstance(f, dict) and any(k in f for k in GROUP + ("filter",))


def _num(v):
    if isinstance(v, bool):
        return None
    if isinstance(v, (int, float)):
        return float(v)
    if isinstance(v, str):
        try:
            return float(v.strip())
        except ValueError:
            return None
    return None


def _bool(v):
    if isinstance(v, bool):
        return v
    if isinstance(v, str) and v.strip().lower() in ("true", "false"):
        return v.strip().lower() == "true"
    return None


def _same(a, b) -> bool:
    return type(a) is type(b) and a == b or (isinstance(a, (int, float)) and not isinstance(a, bool)
                                             and isinstance(b, (int, float)) and not isinstance(b, bool) and a == b)


def coerce_eq(a, b) -> bool:
    if _same(a, b):
        return True
    x, y = _num(a), _num(b)
    if x is not None and y is not None:
        return x == y
    p, q = _bool(a), _bool(b)
    return p is not None and q is not None and p == q


def _path(doc, key: str):
    """Object-only descent (the shard's resolve_path); None when any step is missing."""
    for p in key.split("."):
        if not isinstance(doc, dict) or p not in doc:
            return None
        doc = doc[p]
    return doc


def _fan(doc, key: str, out: list) -> None:
    """Every leaf a dotted path reaches, descending through arrays of objects (resolve_path_multi)."""
    head, _, rest = key.partition(".")
    if isinstance(doc, list):
        for e in doc:
            _fan(e, key, out)
        return
    if not isinstance(doc, dict) or head not in doc:
        return
    v = doc[head]
    if not rest:
        if isinstance(v, list):
            out.extend(v)
        else:
            out.append(v)
        return
    _fan(v, rest, out)


def matches(doc: dict, f) -> bool:
    if not isinstance(f, dict):
        return False
    for c in f.get("must") or []:
        if not condition(doc, c):
            return False
    for c in f.get("must_not") or []:
        if condition(doc, c):
            return False
    should = f.get("should") or []
    if should:
        need = f.get("min_should", 1)
        if isinstance(need, dict):
            need = need.get("min_count", 1)
        if not isinstance(need, int) or isinstance(need, bool) or need < 0:
            return False
        need = min(need, len(should))
        if need and sum(1 for c in should if condition(doc, c)) < need:
            return False
    return True


def condition(doc: dict, c) -> bool:
    if not isinstance(c, dict):
        return False
    if any(k in c for k in GROUP):
        return matches(doc, c)
    if "filter" in c and "key" not in c and "field" not in c:
        inner = c["filter"]
        return inner == {} or (isinstance(inner, dict) and matches(doc, inner))
    key = c.get("key", c.get("field"))
    if not isinstance(key, str):
        return False
    for k in UNSUPPORTED:
        if k in c:
            raise MvsError("UnknownTag", f"filter predicate {k!r} in a delete-by-filter; this reader does not evaluate it")
    v = _path(doc, key) if "." in key else doc.get(key) if isinstance(doc, dict) else None
    extras: list = []
    if "." in key:
        _fan(doc, key, extras)
    null = (v is None) and all(e is None for e in extras)
    if isinstance(c.get("is_null"), bool):
        return null == c["is_null"]
    if isinstance(c.get("exists"), bool):
        return null != c["exists"]
    m = c.get("match")
    if isinstance(m, dict):
        if "value" in m:
            want = m["value"]
            base = any(coerce_eq(i, want) for i in v) if isinstance(v, list) else v is not None and coerce_eq(v, want)
            return base or any(coerce_eq(e, want) for e in extras)
        if isinstance(m.get("any"), list):
            def hit(x):
                return any(coerce_eq(x, w) for w in m["any"])
            base = any(hit(i) for i in v) if isinstance(v, list) else v is not None and hit(v)
            return base or any(hit(e) for e in extras)
        if isinstance(m.get("except"), list):
            def hit(x):
                return any(coerce_eq(x, w) for w in m["except"])
            base = not any(hit(i) for i in v) if isinstance(v, list) else v is None or not hit(v)
            return base and not any(hit(e) for e in extras)
        raise MvsError("UnknownTag", f"match form {sorted(m)}")
    r = c.get("range")
    if isinstance(r, dict):
        def in_num(n):
            for op, ok in (("gte", lambda b: n >= b), ("gt", lambda b: n > b), ("lte", lambda b: n <= b),
                           ("lt", lambda b: n < b)):
                b = r.get(op)
                if isinstance(b, (int, float)) and not isinstance(b, bool) and not ok(b):
                    return False
            return True

        def in_str(s):
            for op, ok in (("gte", lambda b: s >= b), ("gt", lambda b: s > b), ("lte", lambda b: s <= b),
                           ("lt", lambda b: s < b)):
                if op in r:
                    b = r[op]
                    if not isinstance(b, str) or _num(b) is not None:
                        return False
                    if not ok(b):
                        return False
            return True

        if isinstance(v, (int, float)) and not isinstance(v, bool):
            return in_num(v)
        if isinstance(v, str):
            return in_str(v)
        return any(in_num(e) for e in extras if isinstance(e, (int, float)) and not isinstance(e, bool)) or \
            any(in_str(e) for e in extras if isinstance(e, str))
    mt = c.get("match_text")
    if isinstance(mt, dict):
        needle = mt.get("text")
        if not isinstance(needle, str) or not needle:
            return False
        cs = bool(mt.get("case_sensitive", False))
        n = needle if cs else needle.lower()

        def norm(s):
            return s if cs else s.lower()
        if isinstance(v, list):
            base = any(isinstance(e, str) and norm(e) == n for e in v)
        else:
            base = isinstance(v, str) and n in norm(v)
        return base or any(isinstance(e, str) and n in norm(e) for e in extras)
    raise MvsError("UnknownTag", f"filter condition {sorted(c)}")
