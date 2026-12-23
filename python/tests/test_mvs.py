"""The Python reader against the conformance corpus, the shard's own bytes, the SQL table mapping, and each engine."""

import json
from pathlib import Path

import numpy as np
import pyarrow as pa
import pytest

import mvs
from mvs import wal
from mvs.namespace import Namespace
from mvs.store import Store

C = Path(__file__).resolve().parents[2] / "conformance"
CASES = json.loads((C / "cases.json").read_text())


def _doc_digest(p):
    out = {}
    for n, v in sorted(p["vectors"].items()):
        if isinstance(v, dict):
            out[n] = {"kind": "sparse", "indices": [int(i) for i in v["indices"]], "sum": round(float(np.sum(v["values"])), 4)}
        else:
            a = np.asarray(v, np.float64)
            out[n] = {"kind": "multi" if a.ndim == 2 else "dense", "shape": list(a.shape), "sum": round(float(a.sum()), 4)}
    return {"payload": p["payload"], "vectors": out}


@pytest.mark.parametrize("case", sorted(CASES["valid"]))
def test_valid_namespaces_read_as_expected(case):
    exp = json.loads((C / "valid" / case / "expected.json").read_text())
    ns = mvs.open(C / "valid" / case).namespace(exp["namespace"])
    assert ns.head() == exp["commits"]
    assert ns.setsum() == (exp["wal_setsum"], exp["wal_ops"])
    import hashlib

    for n, want in ([] if exp.get("generation") else exp["after_each_commit"].items()):
        ids = sorted(ns.documents(at=int(n)))
        assert len(ids) == want["documents"] and hashlib.sha256("\n".join(ids).encode()).hexdigest() == want["ids_sha256"], n
    if exp.get("generation"):  # compacted by the shard: read through its generation (payloads), the same documents
        got = ns.documents()
        want = exp["final_documents"]
        assert set(got) == set(want)
        for i, p in got.items():
            assert p["payload"] == want[i]["payload"]
            d = _doc_digest(p)["vectors"]
            assert {k: v["shape"] for k, v in d.items()} == {k: v["shape"] for k, v in want[i]["vectors"].items()}
            for k, v in d.items():  # the generation keeps vectors as f16: sums agree to f16 precision
                assert abs(v["sum"] - want[i]["vectors"][k]["sum"]) <= 2e-3 * max(1, v["shape"][0]), (i, k)
        return
    final = {pid: _doc_digest(p) for pid, p in ns.documents().items()}
    assert final == exp["final_documents"]


@pytest.mark.parametrize("case", sorted(CASES["invalid"]))
def test_invalid_namespaces_are_refused_with_their_code(case):
    ns = mvs.open(C / "invalid" / case).namespace("bad")
    with pytest.raises(mvs.MvsError) as e:
        ns.documents()
    assert e.value.code == CASES["invalid"][case]["expect"], str(e.value)


def test_encodes_the_shards_bytes():
    """For every raw-body commit the shard wrote, the same ops, writer, nonce and time encode to the same bytes."""
    same = 0
    for f in sorted((C / "shard").glob("*.wal")):
        b = f.read_bytes()
        if wal.HEADER.unpack_from(b)[2] & wal.ZSTD:
            continue
        c = wal.decode_commit(b)
        assert wal.encode_commit(c["commit"], c["ops"], c["writer"], c["created_ms"], c["nonce"]) == b, f.name
        same += 1
    assert same == 4


def test_tables_follow_the_sql_mapping():
    case = next(k for k in CASES["valid"] if k.startswith("minipeek"))
    ns = mvs.open(C / "valid" / case).namespace()
    ts = mvs.tables(ns, vectors=True)
    assert ts, "a minipeek namespace has collections"
    for name, t in ts.items():
        cols = t.column_names
        assert cols[:2] == ["document_id", "collection_id"] and cols[-1] == "_extra"
        assert t.schema.metadata[b"mvs.commit"] == str(ns.head()).encode()
        if "_vectors" in cols:
            for f in t.schema.field("_vectors").type:
                if (f.metadata or {}).get(b"kind") == b"dense":
                    assert pa.types.is_fixed_size_list(f.type) and f.type.value_type == pa.float32()
    assert not any(n.startswith("mvs_bucket_") for n in ts)


def test_a_value_its_column_cant_hold_goes_to_extra(tmp_path):
    w = mvs.open(tmp_path).writer("ns_x")
    w.upsert("a", {"collection_id": "c", "price": 3, "_internal": {"collection_name": "items"}})
    w.upsert("b", {"collection_id": "c", "price": 4, "_internal": {"collection_name": "items"}})
    w.upsert("c", {"collection_id": "c", "price": "n/a", "_internal": {"collection_name": "items"}})
    w.commit()
    t = mvs.table(mvs.open(tmp_path).namespace(), "items")
    rows = {r["document_id"]: r for r in t.to_pylist()}
    assert t.schema.field("price").type == pa.int64()
    assert rows["c"]["price"] is None and json.loads(rows["c"]["_extra"]) == {"/price": "n/a"}


def test_writer_commits_densely_and_reads_back(tmp_path):
    plane = mvs.open(tmp_path)
    w = plane.writer("ns_demo")
    w.upsert("d1", {"collection_id": "c", "title": "red sofa"}, {"v": [1.0, 0.0]})
    w.upsert("d2", {"collection_id": "c", "title": "blue lamp"}, {"v": [0.0, 1.0]})
    assert w.commit() == 1
    w.patch("d1", {"title": "red velvet sofa"}).delete("d2")
    assert w.commit() == 2
    ns = plane.namespace("ns_demo")
    assert list(ns.documents()) == ["d1"] and ns.documents()["d1"]["payload"]["title"] == "red velvet sofa"
    assert set(ns.documents(at=1)) == {"d1", "d2"}
    with pytest.raises(mvs.MvsError):
        plane.writer("bad/id")


def test_search_from_the_objects(tmp_path):
    w = mvs.open(tmp_path).writer("ns_s")
    for i, v in enumerate([[1, 0], [0.9, 0.1], [0, 1]]):
        w.upsert(f"d{i}", {"collection_id": "c", "n": i}, {"v": v})
    w.commit()
    hits = mvs.search(tmp_path, "v", [1, 0], k=2)
    assert [h[0] for h in hits] == ["d0", "d1"]
    assert [h[0] for h in mvs.search(tmp_path, "v", [1, 0], k=2, where=lambda d: d["n"] > 0)] == ["d1", "d2"]


def _plane(tmp_path):
    w = mvs.open(tmp_path).writer("ns_q")
    rows = [("d1", "food", "slow roasted tomatoes", [1, 0, 0]), ("d2", "food", "sourdough starter", [0.8, 0.2, 0]),
            ("d3", "pets", "the dog sleeps", [0, 0, 1])]
    for i, topic, text, v in rows:
        w.upsert(i, {"document_id": i, "collection_id": "col_1", "topic": topic, "text": text,
                     "_internal": {"collection_name": "notes", "lineage": {"root_object_id": "o_" + i}}}, {"e": v})
    w.commit()
    return tmp_path


def test_duckdb(tmp_path):
    pytest.importorskip("duckdb")
    con = mvs.duckdb(_plane(tmp_path), vectors=True)
    assert con.sql("SELECT topic, count(*) FROM notes GROUP BY 1 ORDER BY 1").fetchall() == [("food", 2), ("pets", 1)]
    assert con.sql('SELECT count(*) FROM "ns_q".notes').fetchall() == [(3,)]
    assert con.sql("SELECT _internal.lineage.root_object_id FROM notes WHERE document_id = 'd3'").fetchall() == [("o_d3",)]
    top = con.sql("SELECT document_id FROM notes ORDER BY array_cosine_similarity(e, [1, 0, 0]::FLOAT[3]) DESC LIMIT 2").fetchall()
    assert [r[0] for r in top] == ["d1", "d2"]


def test_polars(tmp_path):
    pl = pytest.importorskip("polars")
    df = mvs.polars(_plane(tmp_path), "notes").filter(pl.col("topic") == "food").collect()
    assert sorted(df["document_id"].to_list()) == ["d1", "d2"]


def test_pandas(tmp_path):
    pytest.importorskip("pandas")
    df = mvs.pandas(_plane(tmp_path), "notes")
    assert df.groupby("topic").size().to_dict() == {"food": 2, "pets": 1}


def test_datafusion(tmp_path):
    pytest.importorskip("datafusion")
    ctx = mvs.datafusion(_plane(tmp_path))
    out = ctx.sql("SELECT topic, count(*) AS n FROM notes GROUP BY topic ORDER BY topic").to_pydict()
    assert out["topic"] == ["food", "pets"] and out["n"] == [2, 1]


def test_pyarrow_dataset(tmp_path):
    import pyarrow.dataset as pads

    d = mvs.dataset(_plane(tmp_path), "notes")
    assert d.to_table(filter=pads.field("topic") == "pets").column("document_id").to_pylist() == ["d3"]


def test_daft(tmp_path):
    pytest.importorskip("daft")
    df = mvs.daft(_plane(tmp_path), "notes")
    assert sorted(df.where(df["topic"] == "food").to_pydict()["document_id"]) == ["d1", "d2"]


def test_hugging_face_datasets(tmp_path):
    pytest.importorskip("datasets")
    d = mvs.hf(_plane(tmp_path), "notes", vectors=True)
    assert len(d) == 3 and set(d.filter(lambda r: r["topic"] == "pets")["document_id"]) == {"d3"}


def test_torch(tmp_path):
    pytest.importorskip("torch")
    d = mvs.torch(_plane(tmp_path), "notes", "e")
    v, i = d[0]
    assert len(d) == 3 and tuple(v.shape) == (3,)


def test_spark(tmp_path):
    ps = pytest.importorskip("pyspark.sql")
    import shutil

    if not shutil.which("java"):
        pytest.skip("no java")
    s = ps.SparkSession.builder.master("local[1]").getOrCreate()
    assert mvs.spark(s, _plane(tmp_path), "notes").filter("topic = 'food'").count() == 2


def test_ray(tmp_path):
    pytest.importorskip("ray.data")
    ds = mvs.ray(_plane(tmp_path), "notes")
    assert sorted(r["document_id"] for r in ds.filter(lambda r: r["topic"] == "food").take_all()) == ["d1", "d2"]


def test_cli(tmp_path, capsys):
    from mvs.__main__ import main

    _plane(tmp_path)
    assert main(["check", str(tmp_path)]) == 0
    assert "every check passed" in capsys.readouterr().out
    assert main(["check", str(C / "invalid" / "gap")]) == 1


def test_the_fold_is_the_shards():
    """v2/write/apply.rs: an upsert merges payload keys and vectors by name; a patch sets and removes top-level keys."""
    from mvs_format.namespace import apply

    pts: dict = {}
    apply(pts, ("upsert", "a", {"x": [1.0], "y": [2.0]}, {"n": 1, "tag": "a", "a.b": 0, "a": {"b": 1}}))
    apply(pts, ("upsert", "a", {"y": [3.0]}, {}))
    assert pts["a"] == {"payload": {"n": 1, "tag": "a", "a.b": 0, "a": {"b": 1}}, "vectors": {"x": [1.0], "y": [3.0]}}
    apply(pts, ("upsert", "a", {}, {"tag": "b"}))
    assert pts["a"]["payload"]["tag"] == "b" and pts["a"]["payload"]["n"] == 1
    apply(pts, ("patch", "a", {"m": 2}, ["n", "a.b"]))
    assert pts["a"]["payload"] == {"tag": "b", "a": {"b": 1}, "m": 2}
    apply(pts, ("upsert", "s", {}, "text"))
    apply(pts, ("patch", "s", {"m": 2}, []))
    assert pts["s"]["payload"] == "text"
    apply(pts, ("upsert", "s", {}, {"k": 1}))
    assert pts["s"]["payload"] == {"k": 1}
    apply(pts, ("patch", "absent", {"m": 2}, []))
    assert "absent" not in pts


def test_the_shards_multi_vector_generation_holds_the_logged_tokens():
    """ns_6d76663173: tokens read from the shard's MVS_MVF1 objects equal the logged f32 values bit for bit."""
    from mvs_format.namespace import apply

    ns = mvs.open(C / "valid" / "shard-compacted-ns_6d76663173").namespace("ns_6d76663173")
    logged: dict = {}
    for c in ns.commits():
        for op in c["ops"]:
            apply(logged, op)
    got = ns.documents()
    assert set(got) == set(logged) == {"r00", "r01", "r02", "r04", "r05"}
    for i, p in logged.items():
        assert got[i]["payload"] == p["payload"]
        assert set(got[i]["vectors"]) == set(p["vectors"])
        for f, v in p["vectors"].items():
            a, b = np.asarray(v, np.float32), np.asarray(got[i]["vectors"][f], np.float32)
            assert a.shape == b.shape and (a.view(np.uint32) == b.view(np.uint32)).all(), (i, f)
