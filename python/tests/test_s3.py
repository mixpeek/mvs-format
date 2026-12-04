"""The conformance namespaces read over s3:// from an S3-compatible store equal the same namespaces read from disk.

Runs when MVS_TEST_S3 names the copy's root (s3://<bucket>/<prefix>, the conformance/ tree uploaded under it) and
the AWS environment reaches the store (AWS_ENDPOINT_URL for RustFS, SeaweedFS or MinIO). CI's `s3` job uploads the
corpus to RustFS and fails if this module skips."""

import json
import os
from pathlib import Path

import pytest

import mvs
from mvs.table import _plain

S3 = os.environ.get("MVS_TEST_S3")
pytestmark = pytest.mark.skipif(not S3, reason="MVS_TEST_S3 is not set")
C = Path(__file__).resolve().parents[2] / "conformance"
CASES = [p for p in sorted((C / "valid").iterdir()) if (p / "expected.json").exists()] + \
        [p for p in sorted((C / "compacted").iterdir()) if p.is_dir()]


@pytest.mark.parametrize("case", CASES, ids=lambda p: f"{p.parent.name}/{p.name}")
def test_a_namespace_over_s3_equals_it_on_disk(case):
    rel = case.relative_to(C)
    local, remote = mvs.open(case), mvs.open(f"{S3.rstrip('/')}/{rel}")
    ids = local.namespaces()
    assert ids and remote.namespaces() == ids
    for nid in ids:
        a, b = local.namespace(nid), remote.namespace(nid)
        assert b.head() == a.head()
        exp = case / "expected.json"
        if exp.exists():
            e = json.loads(exp.read_text())
            assert b.setsum() == (e["wal_setsum"], e["wal_ops"])
        da, db = a.documents(vectors=True), b.documents(vectors=True)
        assert set(db) == set(da)
        for pid in da:
            assert db[pid]["payload"] == da[pid]["payload"]
            assert _plain(db[pid]["vectors"]) == _plain(da[pid]["vectors"])
        ta, tb = mvs.tables(a), mvs.tables(b)
        assert {k: t.to_pylist() for k, t in tb.items()} == {k: t.to_pylist() for k, t in ta.items()}
    con = mvs.duckdb(f"{S3.rstrip('/')}/{rel}", ids[0])
    for name, t in mvs.tables(local.namespace(ids[0])).items():  # DuckDB over s3:// counts what disk holds
        assert con.sql(f'SELECT count(*) FROM "{name}"').fetchall()[0][0] == t.num_rows
