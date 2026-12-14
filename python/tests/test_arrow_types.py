"""Arrow's canonical types at the reader boundary (research/mvs/2026-12-14-lance-thread-decisions.md, decision 2):
JSON columns carry `arrow.json`, and dense vectors can be read as halffloat."""

import json

import numpy as np
import pyarrow as pa
import pytest

import mvs
from mvs.table import is_json


def _plane(tmp_path, n=200, dim=64):
    w = mvs.open(tmp_path).writer("ns_t")
    rng = np.random.default_rng(0)
    for i in range(n):
        w.upsert(f"d{i}", {"document_id": f"d{i}", "collection_id": "col_1", "spec": {"w": i, "tags": ["a"]},
                           "metadata": {"src": "t"}, "_internal": {"collection_name": "items"}},
                 {"e": rng.normal(size=dim).astype(np.float32).tolist()})
    w.commit()
    return mvs.open(tmp_path).namespace()


def test_json_columns_carry_the_canonical_extension_and_the_old_tag(tmp_path):
    t = mvs.table(_plane(tmp_path), "items")
    for name in ("metadata", "_extra"):
        m = t.schema.field(name).metadata
        assert m[b"ARROW:extension:name"] == b"arrow.json" and m[b"mvs.encoding"] == b"json" and is_json(m)
    assert not is_json(t.schema.field("document_id").metadata)
    assert is_json({b"mvs.encoding": b"json"}), "a reader of the older tag still recognises it"


def test_duckdb_views_type_tagged_columns_as_json(tmp_path):
    pytest.importorskip("duckdb")
    _plane(tmp_path)
    con = mvs.duckdb(tmp_path)
    typ = {r[0]: r[1] for r in con.sql("DESCRIBE items").fetchall()}
    assert typ["metadata"] == "JSON" and typ["_extra"] == "JSON" and typ["document_id"] == "VARCHAR", typ
    assert con.execute("SELECT metadata->>'$.src' FROM items LIMIT 1").fetchone()[0] == "t"


def test_ipc_round_trip_keeps_the_extension(tmp_path):
    t = mvs.table(_plane(tmp_path), "items")
    sink = pa.BufferOutputStream()
    with pa.ipc.new_stream(sink, t.schema) as w:
        w.write_table(t)
    back = pa.ipc.open_stream(sink.getvalue()).read_all()
    f = back.schema.field("metadata")
    assert is_json(f.metadata) or getattr(f.type, "extension_name", None) == "arrow.json"
    assert json.loads(back.column("metadata")[0].as_py() if not hasattr(back.column("metadata")[0], "storage")
                      else back.column("metadata")[0].storage.as_py()) == {"src": "t"}


def test_polars_reads_tables_with_json_columns(tmp_path):
    pytest.importorskip("polars")
    _plane(tmp_path)
    assert mvs.polars(tmp_path, "items").collect().height == 200


def test_float16_vectors_halve_memory_and_match_stored_precision(tmp_path):
    ns = _plane(tmp_path)
    t32 = mvs.table(ns, "items", vectors=True)
    t16 = mvs.table(ns, "items", vectors=True, vector_dtype="float16")
    v32 = t32.column("_vectors").combine_chunks().field("e")
    v16 = t16.column("_vectors").combine_chunks().field("e")
    assert v16.type == pa.list_(pa.float16(), 64)
    assert v16.nbytes * 2 <= v32.nbytes + 64
    a32 = np.asarray(v32.values.to_numpy(zero_copy_only=False), np.float32)
    a16 = np.asarray(v16.values.to_numpy(zero_copy_only=False), np.float32)
    assert np.allclose(a32.astype(np.float16).astype(np.float32), a16)


def test_vector_dtype_is_checked(tmp_path):
    with pytest.raises(ValueError, match="vector_dtype"):
        mvs.tables(_plane(tmp_path), vector_dtype="bfloat16")
