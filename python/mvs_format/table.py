"""A namespace's collections as Arrow tables, per spec/sql-tables.md.

One table per collection, one row per document, read at one pinned commit:

    document_id, collection_id, <one column per top-level field>, metadata, _internal, [_vectors], _extra

- Types come from the schema you pass, or are inferred from the values when there is none. A value its column can't
  hold leaves the cell null and goes to `_extra` under its JSON pointer ("/brand"), so nothing is dropped.
- `_vectors` (off unless asked for) is a struct with one field per vector index: dense as
  fixed_size_list<float32>[dim], multi-vector as list<fixed_size_list<float32>[dim]>, sparse as
  struct<indices: list<int32>, values: list<float32>>. The field metadata names the dimension.
- Every table carries `mvs.namespace` and `mvs.commit` in its schema metadata: the commit every table of one call read.
- A collection's table name is its name when the documents carry it (`_internal.collection_name`), else its id.
  System collections (bucket objects `mvs_bucket_*`, names starting with `_` or `mxp_`) are left out unless asked for.
"""

from __future__ import annotations

import json
from typing import Any

import numpy as np
import pyarrow as pa

from .namespace import Namespace

# `_mvs_namespace` and `internal_id` are tenancy tags Mixpeek's API never shows.
RESERVED = ("document_id", "collection_id", "metadata", "_internal", "_vectors", "_extra", "_mvs_namespace", "internal_id")
# Field metadata on a utf8 column whose values are JSON text (spec/sql-tables.md section 3): Arrow's canonical JSON
# extension type, which DuckDB, pyarrow and Polars read as JSON, plus `mvs.encoding = json`, kept for readers of
# 0.x until the next minor version. A string value that only looks like JSON ('{}') stays untagged, so a reader decodes
# exactly the columns tagged.
JSON_TAG = {b"ARROW:extension:name": b"arrow.json", b"ARROW:extension:metadata": b"", b"mvs.encoding": b"json"}
VECTOR_DTYPES = {"float32": pa.float32(), "float16": pa.float16()}


def is_json(metadata: dict | None) -> bool:
    """Whether field metadata marks a utf8 column as JSON text: `arrow.json`, or the older `mvs.encoding = json`."""
    m = metadata or {}
    return m.get(b"ARROW:extension:name") == b"arrow.json" or m.get(b"mvs.encoding") == b"json"
ARROW = {"string": pa.utf8(), "text": pa.utf8(), "integer": pa.int64(), "number": pa.float64(), "float": pa.float64(),
         "boolean": pa.bool_(), "date": pa.date32(), "datetime": pa.timestamp("us", tz="UTC"),
         "image": pa.utf8(), "audio": pa.utf8(), "video": pa.utf8(), "pdf": pa.utf8(), "excel": pa.utf8()}


def _plain(v: Any) -> Any:
    if isinstance(v, np.ndarray):
        return v.tolist()
    if isinstance(v, dict):
        return {k: _plain(x) for k, x in v.items()}
    if isinstance(v, (list, tuple)):
        return [_plain(x) for x in v]
    return v


def _kind(v: Any) -> str:
    if isinstance(v, bool):
        return "bool"
    if isinstance(v, int):
        return "int"
    if isinstance(v, float):
        return "float"
    if isinstance(v, str):
        return "str"
    if isinstance(v, dict):
        return "dict"
    if isinstance(v, list):
        return "list"
    return "other"


def _infer(values: list) -> pa.DataType | None:
    """The column's type from its values: the most common kind wins, and values of another kind go to _extra.
    None means JSON text (objects or lists with no common shape)."""
    from collections import Counter

    kinds = Counter(_kind(v) for v in values if v is not None)
    if not kinds:
        return None
    if set(kinds) == {"int", "float"}:
        return pa.float64()
    k, n = kinds.most_common(1)[0]
    if sum(1 for c in kinds.values() if c == n) > 1:  # a tie: nothing to call the column's type
        return None
    if k == "bool":
        return pa.bool_()
    if k == "int":
        return pa.float64() if "float" in kinds else pa.int64()
    if k == "float":
        return pa.float64()
    if k == "str":
        return pa.utf8()
    try:
        t = pa.array([v for v in values if _kind(v) == k]).type
        return None if _empty(t) else t
    except (pa.ArrowInvalid, pa.ArrowTypeError, pa.ArrowNotImplementedError, OverflowError):
        return None


def _empty(t) -> bool:
    if pa.types.is_struct(t):
        return t.num_fields == 0 or any(_empty(t.field(i).type) for i in range(t.num_fields))
    if pa.types.is_list(t) or pa.types.is_large_list(t):
        return _empty(t.value_type)
    return pa.types.is_null(t)


def _fits(v: Any, t: pa.DataType) -> bool:
    if isinstance(v, str) and not pa.types.is_string(t):
        return False  # no silent parsing of "3" into a number column
    if isinstance(v, bool) and not pa.types.is_boolean(t):
        return False
    try:
        pa.array([v], type=t)
        return True
    except (pa.ArrowInvalid, pa.ArrowTypeError, pa.ArrowNotImplementedError, OverflowError, TypeError):
        return False


def _vector_field(name: str, vals: list, dtype: str = "float32") -> tuple[pa.Field, pa.Array]:
    """Dense and multi-vector values as `dtype`. float16 is exact for a vector read from a compacted generation (stored
    at f16 precision) and rounds one read from a WAL commit, which holds the f32 the writer sent."""
    et, nt = VECTOR_DTYPES[dtype], np.dtype(dtype)
    sample = next((v for v in vals if v is not None), None)
    if isinstance(sample, dict):  # sparse
        t = pa.struct([("indices", pa.list_(pa.int32())), ("values", pa.list_(pa.float32()))])
        arr = pa.array([None if v is None else {"indices": [int(i) for i in v["indices"]], "values": [float(x) for x in v["values"]]}
                        for v in vals], t)
        return pa.field(name, t, metadata={"kind": "sparse"}), arr
    a0 = np.asarray(sample)
    if a0.ndim == 2:  # multi-vector
        dim = a0.shape[1]
        t = pa.list_(pa.list_(et, dim))
        return pa.field(name, t, metadata={"kind": "multi", "dim": str(dim)}), pa.array(
            [None if v is None else list(np.asarray(v, nt)) for v in vals], t)
    dims = {len(v) for v in vals if v is not None}
    dim = dims.pop() if len(dims) == 1 else None
    t = pa.list_(et, dim) if dim else pa.list_(et)
    flat = [None if v is None else np.asarray(v, nt) for v in vals]
    if dim:
        valid = np.array([v is not None for v in flat])
        data = np.stack([v if v is not None else np.zeros(dim, nt) for v in flat]) if flat else np.zeros((0, dim), nt)
        arr = pa.FixedSizeListArray.from_arrays(pa.array(data.reshape(-1), et), dim, mask=pa.array(~valid))
    else:
        arr = pa.array([None if v is None else list(v) for v in flat], t)
    return pa.field(name, t, metadata={"kind": "dense", **({"dim": str(dim)} if dim else {})}), arr


def _table(rows: list[tuple[str, dict, dict]], schema: dict | None, vectors: bool, meta: dict,
           vector_dtype: str = "float32") -> pa.Table:
    """rows: (document id, payload, vectors)."""
    payloads = [p for _, p, _ in rows]
    fields = []
    for p in payloads:
        for k in p:
            if k not in RESERVED and k not in fields:
                fields.append(k)
    extra: list[dict] = [{} for _ in rows]
    json_cols: set[str] = {"metadata", "_extra"}
    cols: dict[str, pa.Array] = {
        "document_id": pa.array([str(_ident(p, "document_id") or i) for i, p, _ in rows], pa.utf8()),
        "collection_id": pa.array([_ident(p, "collection_id") for p in payloads], pa.utf8()),
    }
    props = ((schema or {}).get("properties") or {}) if schema else {}
    for k in fields:
        vals = [_plain(p.get(k)) for p in payloads]
        want = props.get(k)
        t = ARROW.get((want or {}).get("type")) if want else _infer(vals)
        if t is None:  # objects with no declared properties, mixed values: JSON text, as the spec maps them
            cols[k] = pa.array([None if v is None else json.dumps(v, sort_keys=True) for v in vals], pa.utf8())
            json_cols.add(k)
            continue
        out = []
        for i, v in enumerate(vals):
            if v is None or _fits(v, t):
                out.append(v)
            else:
                out.append(None)
                extra[i]["/" + k.replace("~", "~0").replace("/", "~1")] = v
        cols[k] = pa.array(out, t)
    md = [_plain(p.get("metadata")) for p in payloads]
    if any(v is not None for v in md):
        cols["metadata"] = pa.array([None if v is None else json.dumps(v, sort_keys=True) for v in md], pa.utf8())
    internals = [{k: v for k, v in (_plain(p.get("_internal")) or {}).items()
                  if k not in ("internal_id", "namespace_id", "_acl", "collection_name")} for p in payloads]
    if any(internals):
        t = _infer(internals)
        cols["_internal"] = pa.array(internals, t) if t is not None else pa.array([json.dumps(v, sort_keys=True) for v in internals], pa.utf8())
        if t is None:
            json_cols.add("_internal")
    schema_fields = [pa.field(n, a.type, metadata=JSON_TAG if n in json_cols else None) for n, a in cols.items()]
    arrays = list(cols.values())
    if vectors:
        names = sorted({n for _, _, v in rows for n in v})
        if names:
            vf = [_vector_field(n, [v.get(n) for _, _, v in rows], vector_dtype) for n in names]
            st = pa.StructArray.from_arrays([a for _, a in vf], fields=[f for f, _ in vf])
            schema_fields.append(pa.field("_vectors", st.type))
            arrays.append(st)
    schema_fields.append(pa.field("_extra", pa.utf8(), metadata=JSON_TAG))
    arrays.append(pa.array([json.dumps(e, sort_keys=True) if e else None for e in extra], pa.utf8()))
    return pa.Table.from_arrays(arrays, schema=pa.schema(schema_fields, metadata={k: str(v) for k, v in meta.items()}))


def _ident(payload: dict, key: str):
    """`document_id` or `collection_id`: top level, else under `_internal`, where Mixpeek keeps them for documents
    it writes for bucket objects. The API shows both at the top level either way."""
    return payload.get(key) or (payload.get("_internal") or {}).get(key)


def collection_name(payload: dict, names: dict | None = None) -> str | None:
    i = payload.get("_internal") or {}
    cid = _ident(payload, "collection_id")
    return (names or {}).get(cid) or i.get("collection_name") or cid


def is_system(name: str, payload: dict) -> bool:
    cid = str(_ident(payload, "collection_id") or "")
    return cid.startswith("mvs_bucket_") or name.startswith("_") or name.startswith("mxp_")


def tables(ns: Namespace, at: int | None = None, vectors: bool = False, schemas: dict | None = None,
           include_system: bool = False, names: dict | None = None, vector_dtype: str = "float32") -> dict[str, pa.Table]:
    """Every collection of the namespace as an Arrow table, all read at the same commit.

    `vector_dtype="float16"` returns dense and multi-vector columns as halffloat, half the memory of float32 and exact
    for vectors read from a compacted generation, which stores them at f16 precision.

    MVS stores collection ids, not names, so a table is named by its collection id unless `names` maps ids to names
    ({"col_cd0127840b": "products"}, as Mixpeek's collection list returns them)."""
    if vector_dtype not in VECTOR_DTYPES:
        raise ValueError(f"vector_dtype must be one of {', '.join(VECTOR_DTYPES)}, not {vector_dtype!r}")
    pin = ns.head() if at is None else at
    groups: dict[str, list] = {}
    for pid, p in ns.documents(at=pin, vectors=vectors).items():
        name = collection_name(p["payload"], names) or "documents"
        if not include_system and is_system(name, p["payload"]):
            continue
        groups.setdefault(name, []).append((pid, p["payload"], p["vectors"]))
    meta = {"mvs.namespace": ns.id, "mvs.commit": pin}
    return {name: _table(rows, (schemas or {}).get(name), vectors, {**meta, "mvs.collection": name}, vector_dtype)
            for name, rows in sorted(groups.items())}


def table(ns: Namespace, collection: str | None = None, **kw) -> pa.Table:
    ts = tables(ns, **kw)
    if collection is None:
        if len(ts) != 1:
            raise KeyError(f"namespace {ns.id} has {len(ts)} collections ({', '.join(ts)}); name one")
        return next(iter(ts.values()))
    if collection not in ts:
        raise KeyError(f"no collection {collection!r} in {ns.id} ({', '.join(ts)})")
    return ts[collection]
