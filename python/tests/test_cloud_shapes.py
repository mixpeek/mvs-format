"""Shapes Mixpeek's own namespaces carry that minipeek's don't: the shard's filter grammar on delete-by-filter ops,
identity kept under `_internal`, tenancy tags, and string values that only look like JSON. Each was met reading a
production namespace and comparing it with the API (lifecycle/check.py)."""

import json

import pytest

import mvs
from mvs import qfilter
from mvs.namespace import apply
from mvs.wal import MvsError


def test_a_shard_filter_delete_removes_exactly_the_matching_rows():
    points = {}
    for i, ts in enumerate([10.0, 20.0, 30.0]):
        apply(points, ("upsert", f"p{i}", {}, {"_internal": {"collection_id": "col_a"}, "occurred_at_ts": ts}))
    apply(points, ("upsert", "other", {}, {"_internal": {"collection_id": "col_b"}, "occurred_at_ts": 1.0}))
    # The form a retention sweep wrote into a production WAL.
    f = {"must": [{"field": "_internal.collection_id", "match": {"value": "col_a"}},
                  {"field": "occurred_at_ts", "range": {"lt": 25.0}}]}
    apply(points, ("delete_by_filter", f))
    assert sorted(points) == ["other", "p2"]


@pytest.mark.parametrize("cond,doc,want", [
    ({"key": "n", "match": {"value": "5"}}, {"n": 5}, True),          # a numeric string equals its number
    ({"key": "b", "match": {"value": "true"}}, {"b": True}, True),
    ({"key": "tags", "match": {"value": "x"}}, {"tags": ["x", "y"]}, True),
    ({"key": "tags", "match": {"any": ["z", "y"]}}, {"tags": ["x", "y"]}, True),
    ({"key": "c", "match": {"except": ["a"]}}, {"c": "a"}, False),
    ({"key": "c", "match": {"except": ["a"]}}, {}, True),
    ({"key": "s", "range": {"gte": "b"}}, {"s": "c"}, True),
    ({"key": "a.name", "match": {"value": "Y"}}, {"a": [{"name": "X"}, {"name": "Y"}]}, True),
    ({"key": "m", "is_null": True}, {}, True),
    ({"key": "m", "exists": True}, {"m": 0}, True),
    ({"key": "t", "match_text": {"text": "WORLD"}}, {"t": "hello world"}, True),
    ({"should": [{"key": "a", "match": {"value": 1}}, {"key": "b", "match": {"value": 1}}]}, {"b": 1}, True),
    ({"must_not": [{"key": "a", "match": {"value": 1}}]}, {"a": 1}, False),
])
def test_shard_conditions(cond, doc, want):
    assert qfilter.matches(doc, {"must": [cond]}) is want


def test_a_predicate_this_reader_does_not_evaluate_is_refused():
    with pytest.raises(MvsError) as e:
        qfilter.matches({"g": [0, 0]}, {"must": [{"key": "g", "geo_radius": {"center": [0, 0], "radius": 1}}]})
    assert e.value.code == "UnknownTag"


def _plane(tmp_path, ops):
    w = mvs.open(tmp_path).writer("ns_shapes")
    for op in ops:
        getattr(w, op[0])(*op[1:])
    w.commit()
    return mvs.open(tmp_path).namespace("ns_shapes")


def test_identity_under_internal_and_tenancy_tags(tmp_path):
    ns = _plane(tmp_path, [
        ("upsert", "p1", {"_internal": {"document_id": "doc_1", "collection_id": "col_obj"}, "blob_type": "text",
                          "_mvs_namespace": "ns_shapes", "internal_id": "int_x"}),
        ("upsert", "p2", {"document_id": "doc_2", "collection_id": "col_obj", "blob_type": "image"}),
    ])
    t = mvs.table(ns, "col_obj", include_system=True)
    assert sorted(t.column("document_id").to_pylist()) == ["doc_1", "doc_2"]
    assert t.column("collection_id").to_pylist() == ["col_obj", "col_obj"]
    assert "_mvs_namespace" not in t.column_names and "internal_id" not in t.column_names


def test_json_text_columns_are_tagged_and_json_looking_strings_are_not(tmp_path):
    ns = _plane(tmp_path, [
        ("upsert", "p1", {"collection_id": "col_q", "query_text": "{}", "inputs": {"a": 1}, "mixed": 1}),
        ("upsert", "p2", {"collection_id": "col_q", "query_text": '{"query": "x"}', "inputs": {"b": [1]}, "mixed": "s"}),
    ])
    t = mvs.table(ns, "col_q")
    tag = {f.name: (f.metadata or {}).get(b"mvs.encoding") for f in t.schema}
    assert tag["query_text"] is None and t.column("query_text").to_pylist() == ["{}", '{"query": "x"}']
    assert tag["_extra"] == b"json"
    # however a reader decodes the tagged columns, it gets the stored values back
    rows = t.to_pylist()
    for r in rows:
        for k, v in list(r.items()):
            if tag.get(k) == b"json" and isinstance(v, str):
                r[k] = json.loads(v)
    assert [r["query_text"] for r in rows] == ["{}", '{"query": "x"}']


def test_names_maps_collection_ids_to_table_names(tmp_path):
    ns = _plane(tmp_path, [("upsert", "p1", {"collection_id": "col_cd01", "title": "a"})])
    assert list(mvs.tables(ns, names={"col_cd01": "products"})) == ["products"]
    assert list(mvs.tables(ns)) == ["col_cd01"]
