"""mvs.postgres without a server: the column types, the rows a view's function returns, and the statements that keep a
reader from making the server read another path. sql/e2e.py runs the same views in a real PostgreSQL."""

import json

import pytest

import mvs

pytest.importorskip("pyarrow")

from mvs import postgres  # noqa: E402


def _plane(tmp_path):
    w = mvs.open(tmp_path).writer("ns_pg")
    for i in range(6):
        w.upsert(f"p{i}", {
            "document_id": f"doc_{i}", "collection_id": "col_items", "title": f"t{i}", "price": 1.5 * i, "qty": i,
            "in_stock": i % 2 == 0, "tags": ["a", "b"], "metadata": {"source": "s3"},
            "created_at": "2026-12-05T10:00:00Z", "_internal": {"collection_name": "items"},
        }, vectors={"embedding": [float(i), 1.0, 0.5]})
    w.commit()
    return str(tmp_path)


def test_columns_map_every_type(tmp_path):
    root = _plane(tmp_path)
    _, head, ts = postgres.tables(root, "ns_pg", refresh=0)
    cols = {c: t for c, t, _, _ in postgres.columns(ts["items"])}
    assert cols["document_id"] == "text"
    assert cols["price"] == "double precision"
    assert cols["qty"] == "bigint"
    assert cols["in_stock"] == "boolean"
    assert cols["tags"] == "text[]"
    assert cols["metadata"] == "jsonb"
    assert cols["embedding"] == "vector(3)"
    assert all(d for _, _, _, d in postgres.columns(ts["items"])), "every column is described"


def test_rows_are_what_the_reader_holds(tmp_path):
    root = _plane(tmp_path)
    rows = sorted(postgres.rows(root, "ns_pg", "items"), key=lambda r: r["document_id"])
    assert len(rows) == 6
    assert rows[2]["embedding"] == "[2.0,1.0,0.5]"
    assert json.loads(rows[0]["metadata"]) == {"source": "s3"}
    assert postgres.rows(root, "ns_pg", "absent") == []


def test_a_new_commit_is_read_after_the_refresh_window(tmp_path):
    root = _plane(tmp_path)
    postgres.tables(root, "ns_pg", refresh=0)
    mvs.open(root).writer("ns_pg").delete("p0").commit()
    _, _, ts = postgres.tables(root, "ns_pg", refresh=0)
    assert ts["items"].num_rows == 5


def test_ddl_quotes_names_and_fixes_the_path(tmp_path):
    root = _plane(tmp_path)
    sts = postgres.ddl(root, "ns_pg", 'we"ird')
    assert sts[0] == 'CREATE SCHEMA IF NOT EXISTS "we""ird"'
    fn = next(s for s in sts if s.startswith("CREATE OR REPLACE FUNCTION"))
    assert repr(root) in fn.replace("''", "'"), "the namespace path is fixed in the function body"
    assert any(s.startswith('COMMENT ON COLUMN "we""ird"."items"."embedding"') and "<=>" in s for s in sts)


def test_only_the_owner_can_name_a_path():
    revoked = [s for s in postgres.INSTALL if s.startswith("REVOKE")]
    assert {s.split("FUNCTION ")[1].split("(")[0] for s in revoked} == {"mvs.attach", "mvs.attach_mixpeek", "mvs.namespaces", "mvs.grant_reader"}
    assert all(s.endswith("FROM PUBLIC") for s in revoked)
