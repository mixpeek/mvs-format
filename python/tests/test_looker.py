"""Looker's path: the generated LookML, and the Postgres-wire endpoint answering the SQL Looker's PostgreSQL dialect
writes for it. The field-by-field comparison is lifecycle/looker.py's; this runs it on a namespace holding every type
the generator maps."""

import importlib.util
import threading
import time
from pathlib import Path

import pytest

import mvs

lkml = pytest.importorskip("lkml")
psycopg = pytest.importorskip("psycopg")
pytest.importorskip("buenavista")

ROOT = Path(__file__).resolve().parents[2]


def _check():
    spec = importlib.util.spec_from_file_location("looker_check", ROOT / "lifecycle" / "looker.py")
    m = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(m)
    return m


def _plane(tmp_path):
    w = mvs.open(tmp_path).writer("ns_looker")
    for i in range(12):
        w.upsert(f"p{i}", {
            "document_id": f"doc_{i}", "collection_id": "col_items",
            "title": ["red", "green", "blue"][i % 3] if i != 5 else None,
            "price": 1.5 * i, "qty": i % 4, "in_stock": i % 2 == 0,
            "tags": ["a", "b"] if i % 2 else ["c"],
            "parts": [{"k": i, "v": "x"}, {"k": i + 0.5, "v": None}],
            "Weird Name": "x" if i < 6 else "y",
            "created_at": f"2026-0{1 + i % 9}-1{i % 10}T0{i % 10}:15:00Z",
            "metadata": {"source": "s3"},
            "_internal": {"collection_name": "items", "created_at": f"2026-12-0{1 + i % 4}T10:00:00+00:00",
                          "blob": {"kind": "image", "bytes": 100 * i}},
        })
    w.upsert("q1", {"document_id": "doc_q", "collection_id": "col_other", "n": 1, "_internal": {"collection_name": "2 other"}})
    w.commit()
    return tmp_path


def test_lookml_parses_and_names_every_column(tmp_path):
    files = mvs.lookml(_plane(tmp_path), connection="mvs_pg")
    assert sorted(files) == ["ns_looker.model.lkml", "views/f_2_other.view.lkml", "views/items.view.lkml"]
    model = lkml.load(files["ns_looker.model.lkml"])
    assert model["connection"] == "mvs_pg" and {e["name"] for e in model["explores"]} == {"items", "f_2_other"}
    v = lkml.load(files["views/items.view.lkml"])["views"][0]
    dims = {d["name"]: d for d in v["dimensions"]}
    groups = {g["name"]: g for g in v["dimension_groups"]}
    assert v["sql_table_name"].strip() == '"ns_looker"."items"'
    assert dims["document_id"]["primary_key"] == "yes"
    assert dims["price"]["type"] == "number" and dims["in_stock"]["type"] == "yesno"
    assert dims["weird_name"]["sql"].strip() == '${TABLE}."Weird Name"'
    assert dims["tags"]["sql"].startswith("array_to_string(")
    assert dims["metadata"]["description"] == "JSON text."
    assert dims["parts"]["sql"].startswith("CAST(to_json(")
    assert dims["internal__blob__bytes"]["group_label"] == "_internal"
    assert set(groups) == {"created_at", "internal__created_at"}
    assert groups["created_at"]["timeframes"] == ["raw", "time", "date", "week", "month", "quarter", "year"]
    assert v["measures"][0]["type"] == "count"


def test_every_field_answers_through_the_endpoint_as_python_computes_it(tmp_path, capsys):
    rc = _check().main(["--store", str(_plane(tmp_path))])
    out = capsys.readouterr().out
    assert rc == 0, out
    assert '"psycopg_queries_equal": "33 of 33"' in out, out


def test_refresh_serves_a_newer_commit(tmp_path):
    root = _plane(tmp_path)
    srv = mvs.serve(root, port=0, refresh=0.05)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        url = f"host=127.0.0.1 port={srv.server_address[1]} user=u dbname=mvs"
        with psycopg.connect(url, autocommit=True) as c:
            assert c.execute("SELECT COUNT(*) FROM items").fetchone()[0] == 12
            w = mvs.open(root).writer("ns_looker")
            w.upsert("p99", {"document_id": "doc_99", "collection_id": "col_items", "added_later": 7,
                             "_internal": {"collection_name": "items"}})
            w.upsert("n1", {"document_id": "doc_n", "collection_id": "col_new", "_internal": {"collection_name": "fresh"}})
            w.commit()
            time.sleep(0.1)
            assert c.execute("SELECT COUNT(*), SUM(added_later) FROM items").fetchone() == (13, 7)
            assert c.execute('SELECT COUNT(*) FROM "ns_looker"."fresh"').fetchone()[0] == 1
    finally:
        srv.shutdown()
        srv.server_close()


def test_statements_that_change_the_catalog_are_refused(tmp_path):
    srv = mvs.serve(_plane(tmp_path), port=0)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    try:
        with psycopg.connect(f"host=127.0.0.1 port={srv.server_address[1]} user=u dbname=mvs", autocommit=True) as c:
            for sql in ["DROP VIEW items", "CREATE TABLE t AS SELECT 1", "PREPARE p AS SELECT 1",
                        "SELECT 1; DROP VIEW items", "COPY (SELECT 1) TO 'x.csv'", "ATTACH 'x.db'"]:
                with pytest.raises(psycopg.Error):
                    c.execute(sql)
            assert c.execute("SELECT COUNT(*) FROM items WHERE price > %s", (3,)).fetchone()[0] == 9
    finally:
        srv.shutdown()
        srv.server_close()


def test_listening_beyond_loopback_needs_a_password(tmp_path):
    with pytest.raises(ValueError):
        mvs.serve(_plane(tmp_path), host="0.0.0.0", port=0)
