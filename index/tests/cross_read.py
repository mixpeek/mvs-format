"""The second implementation reads what mvs-index wrote: build a generation and append WAL commits with the Rust
binary, then read every vector, payload and commit back with the pure-Python reader and compare with the input.

    python index/tests/cross_read.py index/target/release/mvs-index
"""

import json
import subprocess
import sys
import tempfile
from pathlib import Path

import numpy as np

import mvs
from mvs import accel
from mvs.generation import current

BIN = sys.argv[1]
rng = np.random.default_rng(7)
n, dim = 2000, 64
with tempfile.TemporaryDirectory() as tmp:
    t = Path(tmp)
    v = rng.standard_normal((n, dim)).astype("<f4")
    np.save(t / "v.npy", v)
    rows = [{"id": f"d{i}", "n": i, "label": ["a", "b", "rare"][min(i % 50, 2)], "nested": {"x": i % 7}} for i in range(n)]
    (t / "p.jsonl").write_text("".join(json.dumps(r) + "\n" for r in rows))
    plane = t / "plane"
    subprocess.run([BIN, "build", "--uri", str(plane), "--ns", "ns_x", "--vectors", str(t / "v.npy"),
                    "--payloads", str(t / "p.jsonl"), "--keyword", "label", "--numeric", "n",
                    "--partition-rows", "500"], check=True, capture_output=True)
    # (rabitq1 sign codes, the default; rq4 and rabitq1pr generations are verified below)
    extra = rng.standard_normal((30, dim)).astype("<f4")
    np.save(t / "a.npy", extra)
    (t / "a.jsonl").write_text("".join(json.dumps({"id": f"new{i}", "n": n + i}) + "\n" for i in range(30)))
    subprocess.run([BIN, "append", "--uri", str(plane), "--ns", "ns_x", "--vectors", str(t / "a.npy"),
                    "--payloads", str(t / "a.jsonl"), "--batch", "10"], check=True, capture_output=True)

    ns = mvs.open(plane).namespace("ns_x")
    g = current(ns)
    vecs, pays = g.vectors(), g.payloads()
    assert len(vecs) == n and len(pays) == n, (len(vecs), len(pays))
    m = np.stack([vecs[f"d{i}"]["e"] for i in range(n)])
    err = float(np.abs(m - v).max())
    assert err <= np.abs(v).max() * 2 ** -10, err  # f16 rounding
    for r in rows:
        want = {k: x for k, x in r.items() if k != "id"}
        assert pays[r["id"]] == want, (r["id"], pays[r["id"]])
    assert ns.head() == 3, ns.head()
    _, ops = ns.setsum()
    assert ops == 30, ops
    # The answer through the Rust searcher includes an appended row equal to the query.
    np.save(t / "q.npy", extra[:1])
    out = subprocess.run([BIN, "search", "--uri", str(plane), "--ns", "ns_x", "--queries", str(t / "q.npy"),
                          "--budget", "100000000", "--rerank", "4000"], check=True, capture_output=True, text=True).stdout
    hits = json.loads(out)["hits"]
    assert hits[0]["id"] == "new0", hits[:2]
    # The index objects mvs-index wrote verify against the second reader, for each code kind, and each check fires
    # when what it compares against is off (so a clean verify is not a vacuous one).
    assert accel.verify(ns) == [], accel.verify(ns)
    for codes in ("rq4", "rabitq1pr"):
        p2 = t / f"plane-{codes}"
        subprocess.run([BIN, "build", "--uri", str(p2), "--ns", "ns_x", "--vectors", str(t / "v.npy"),
                        "--payloads", str(t / "p.jsonl"), "--keyword", "label", "--numeric", "n",
                        "--partition-rows", "500", "--codes", codes], check=True, capture_output=True)
        ns2 = mvs.open(p2).namespace("ns_x")
        assert accel.verify(ns2) == [], (codes, accel.verify(ns2))
    ns2 = mvs.open(t / "plane-rq4").namespace("ns_x")
    real_secs, real_apply = accel._section_codes, accel.Rotation.apply
    try:
        # The code sections' rows, off by one byte: every copy and every column page must now disagree.
        accel._section_codes = lambda secs, codes, dim: [[b"x" + r for r in rows] for rows in real_secs(secs, codes, dim)]
        got = accel.verify(ns2)
        accel._section_codes = real_secs
        assert any("copied codes differ" in g for g in got) and any("code column page" in g for g in got), got
        # Levels decoded half a unit off: they no longer reproduce the rerank rows.
        real_rq4 = accel.rq4_rows
        accel.rq4_rows = lambda sec, dim: {**real_rq4(sec, dim), "lo": real_rq4(sec, dim)["lo"] + 0.5}
        assert any("does not reproduce its rerank rows" in g for g in accel.verify(ns2))
        accel.rq4_rows = real_rq4
        # A rotation other than the spec's fails the spec's test vector before anything is compared.
        accel.Rotation.apply = lambda self, v: real_apply(self, v) + 0.5
        try:
            accel.verify(ns2)
            raise AssertionError("a wrong rotation passed")
        except mvs.MvsError as e:
            assert "test vector" in str(e), e
    finally:
        accel._section_codes, accel.Rotation.apply = real_secs, real_apply
    assert subprocess.run([sys.executable, "-m", "mvs", "check", str(t / "plane-rq4")]).returncode == 0
    print(f"python read {n} vectors (max f16 error {err:.2e}), {n} payloads and 3 commits of 30 ops that mvs-index wrote, "
          "and verified its index objects for rabitq1, rabitq1pr and rq4")
