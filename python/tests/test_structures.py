"""STRUCTURES: each vector kind round-trips through a namespace and its fixture's query ranks as it says, through the
search function the entry names; and the tag registry matches the spec's table."""

import re
from pathlib import Path

import pytest

import mvs_format as mvs


@pytest.mark.parametrize("s", mvs.STRUCTURES, ids=lambda s: s["name"])
def test_each_structure_round_trips_and_ranks_its_fixture(tmp_path, s):
    w = mvs.open(tmp_path).writer(f"ns_{s['name']}")
    for doc_id, vec in s["fixture"]["docs"].items():
        w.upsert(doc_id, {"name": doc_id}, {"v": vec})
    w.commit()
    hits = getattr(mvs, s["search"])(tmp_path, "v", s["fixture"]["query"], k=10, namespace=f"ns_{s['name']}")
    assert [h[0] for h in hits] == s["fixture"]["expected"]
    assert hits[0][2] == {"name": s["fixture"]["expected"][0]}


def test_every_wal_kind_is_listed():
    src = (Path(mvs.__file__).parent / "wal.py").read_text()
    kinds = set(re.findall(r'if tag == "(\w+)"', src))
    assert kinds == {s["wal_kind"] for s in mvs.STRUCTURES}


def test_tag_registry_is_the_specs_table():
    spec = (Path(__file__).resolve().parents[2] / "spec" / "format-v2.md").read_text()
    table = spec[spec.index("| Key | Accepted values | Class |"):]
    table = table[:table.index("\n\n")]
    keys = set()
    for row in table.splitlines()[2:]:
        keys |= set(re.findall(r"`(\w+)`", row.split("|")[1]))
    assert keys == set(mvs.TECHNIQUE_TAGS)
    for row in table.splitlines()[2:]:
        cells = [c.strip() for c in row.split("|")[1:4]]
        for key in re.findall(r"`(\w+)`", cells[0]):
            t = mvs.TECHNIQUE_TAGS[key]
            vals = re.findall(r"`([\w]+)`", cells[1])
            assert (t["values"] or []) == vals, key
            assert t["shaping"] == ("shaping" in cells[2]), key
            want = "dense" if "dense only" in cells[2] else "multi" if "multi-vector only" in cells[2] else "any"
            assert t["applies_to"] == want, key


def test_sparse_scores_by_shared_indices(tmp_path):
    w = mvs.open(tmp_path).writer("ns_sp")
    w.upsert("a", {}, {"s": {"indices": [1, 2], "values": [2.0, 3.0]}})
    w.upsert("b", {}, {"s": {"indices": [7], "values": [9.0]}})
    w.commit()
    hits = mvs.search_sparse(tmp_path, "s", {"indices": [2, 7], "values": [1.0, 0.5]}, namespace="ns_sp")
    assert [(h[0], h[1]) for h in hits] == [("b", 4.5), ("a", 3.0)]
