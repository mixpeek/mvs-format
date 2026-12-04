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
    print(f"python read {n} vectors (max f16 error {err:.2e}), {n} payloads and 3 commits of 30 ops that mvs-index wrote")
