"""The generation mvs-index wrote in conformance/index/, read by the pure-Python reader: every vector at f16
precision, every payload, and every rq4 section, code copy, code column and footer copy (spec B.4.6, B.7.9)."""

import json
from pathlib import Path

import numpy as np

import mvs
from mvs import accel
from mvs.generation import current

CASE = Path(__file__).resolve().parents[2] / "conformance" / "index" / "rq4-ns_rq4conf"


def test_the_rotation_matches_the_spec_test_vector():
    accel.check_rotation()


def test_rq4_generation_reads_and_verifies():
    ns = mvs.open(CASE).namespace("ns_rq4conf")
    g = current(ns)
    assert g.meta["fields"]["e"]["tags"]["codes"] == "rq4"
    v = np.load(CASE / "source" / "v.npy")
    rows = [json.loads(line) for line in (CASE / "source" / "p.jsonl").read_text().splitlines()]
    vecs, pays = g.vectors(), g.payloads()
    assert len(vecs) == len(rows) == len(pays)
    for i, r in enumerate(rows):
        assert np.abs(vecs[r["id"]]["e"] - v[i]).max() <= np.abs(v[i]).max() * 2 ** -10
        assert pays[r["id"]] == {k: x for k, x in r.items() if k != "id"}
    parts = g.meta["postings"]
    assert parts["label"]["parts"]["e"]["copies"]["values"] >= 1
    assert parts["n"]["parts"]["e"]["copies"]["rows"] == len(rows)
    assert accel.verify(ns) == []


def test_check_verifies_the_optional_objects():
    from mvs.__main__ import main

    assert main(["check", str(CASE)]) == 0
