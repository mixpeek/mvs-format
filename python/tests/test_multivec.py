"""Multi-vector fields: the MVS_MVF1 object (spec B.10) written and read, against bytes and scores the MVS shard's own
code produced (conformance/mvf1/), and a generation that holds one, read through meta.json format 3."""

import json
import shutil
import struct
import subprocess
import sys
from pathlib import Path

import numpy as np
import pytest
import xxhash

import mvs_format as mvs
from mvs_format import multivec as mv
from mvs_format.generation import current
from mvs_format.wal import MvsError

ROOT = Path(__file__).resolve().parents[2]
MVF1 = ROOT / "conformance" / "mvf1"
COMPACTED = ROOT / "conformance" / "valid" / "shard-compacted-ns_77046edabf"


def bits(x: float) -> str:
    return "%08x" % struct.unpack("<I", struct.pack("<f", x))[0]


@pytest.fixture(scope="module")
def shard():
    return {"obj": (MVF1 / "field.mvf").read_bytes(), "ref": json.loads((MVF1 / "multi.json").read_text()),
            "docs": json.loads((MVF1 / "docs.json").read_text())["docs"],
            "scores": json.loads((MVF1 / "scores.json").read_text())}


def test_the_writer_makes_the_shards_bytes(shard):
    obj, sections = mv.encode([(d["id"], d["tokens"]) for d in shard["docs"]])
    assert obj == shard["obj"]
    assert mv.multi_ref(shard["ref"]["obj"]["key"], obj, sections) == shard["ref"]


def test_the_reader_reads_the_shards_object(shard):
    f = mv.MultiField(shard["obj"], shard["ref"])
    assert f.ids() == [d["id"] for d in shard["docs"]]
    for d in shard["docs"]:
        t = f.tokens(d["id"])
        assert t.dtype == np.float32 and np.array_equal(t, np.asarray(d["tokens"], np.float32))
    # The rounding edges: 0.5, 1.5 and 2.5 of 127 round away from zero (numpy's rint would give 0, 2 and 2).
    assert f.rows8("d-edges")[12:24].hex() == "0000fe427f01ff02fe03fd40"  # amax 127.0, then the int8 values


def test_maxsim_gives_the_shards_scores_bit_for_bit(shard):
    f = mv.MultiField(shard["obj"], shard["ref"])
    n = 0
    for q in shard["scores"]:
        for d in q["docs"]:
            assert bits(mv.maxsim_rows8(q["tokens"], f.rows8(d["id"]), f.get(d["id"])["dim"])) == d["tok8_bits"]
            assert bits(mv.maxsim(q["tokens"], f.tokens(d["id"]))) == d["f32_bits"]
            n += 1
    assert n == 12
    q8 = shard["scores"][0]
    want = sorted(q8["docs"], key=lambda d: (-d["tok8"], d["id"]))
    ids = {d["id"] for d in want}
    assert [i for i, _ in f.search(q8["tokens"], k=10, ids=ids)] == [d["id"] for d in want]


def test_round_trip_and_maxsim():
    rng = np.random.default_rng(7)
    docs = [(f"doc{i:02d}", rng.standard_normal((1 + i % 5, 16)).astype(np.float32)) for i in range(12)]
    obj, sec = mv.encode(docs)
    f = mv.MultiField(obj, mv.multi_ref("k", obj, sec))
    n = sum(len(t) for _, t in docs)
    assert (sec["docs"], sec["tokens"], sec["floats"]) == (12, n, 16 * n)
    for i, t in docs:
        assert np.array_equal(f.tokens(i), t)
    # A document's own tokens find it first, and MaxSim against itself is its token count.
    q = docs[4][1]
    assert f.search(q, k=1)[0][0] == "doc04"
    assert mv.maxsim(q, q) == pytest.approx(len(q), abs=1e-5)
    # The int8 rows stay close to the exact score.
    assert mv.maxsim_rows8(q, f.rows8("doc04"), 16) == pytest.approx(len(q), abs=0.02)
    # A zero token scores 0, and a query of another dimension is refused.
    assert mv.maxsim([[0.0, 0.0]], [[1.0, 0.0]]) == 0.0
    with pytest.raises(MvsError):
        f.search(np.ones((2, 8)))


def test_the_writer_refuses_what_the_shard_refuses():
    t = [[1.0, 2.0]]
    for bad in ([("b", t), ("a", t)], [("a", t), ("a", t)], [("a", [])], [("a", [[1.0, 2.0], [1.0]])]):
        with pytest.raises((MvsError, ValueError)):
            mv.encode(bad)


def test_the_reader_refuses_a_changed_byte(shard):
    obj, ref = shard["obj"], shard["ref"]
    for at in (ref["dir"]["off"] + 3, ref["tok8"]["off"] + 1, ref["tok32"]["off"] + 5):
        bad = bytearray(obj)
        bad[at] ^= 0x40
        with pytest.raises(MvsError) as e:
            mv.MultiField(bytes(bad), ref)
        assert e.value.code == "DigestMismatch"
    v2 = bytearray(obj)
    v2[8] = 2
    with pytest.raises(MvsError) as e:
        mv.MultiField(bytes(v2), ref)
    assert e.value.code == "UnknownTag"
    with pytest.raises(MvsError):
        mv.MultiField(obj, {**ref, "docs": ref["docs"] + 1})
    d = obj[ref["dir"]["off"]: ref["dir"]["off"] + ref["dir"]["len"]]
    with pytest.raises(MvsError):
        mv.decode_dir(d, ref["docs"], ref["tok8"]["len"] + 1, ref["tok32"]["len"])


def _xxh(b: bytes) -> int:
    return xxhash.xxh3_64_intdigest(b)


def _with_multi(tmp_path, tokens: dict, meta_edit=None) -> Path:
    """The shard-compacted corpus namespace with a multi-vector field `colbert` added to its generation, as the
    shard's writer adds one: the object under blobs/mv/, listed in `blobs`, recorded under `multi`, format 3."""
    root = tmp_path / "plane"
    shutil.copytree(COMPACTED, root)
    nsd = root / "ns" / "ns_77046edabf"
    chain = next((nsd / "chain").glob("*.json"))
    entry = json.loads(chain.read_text())
    meta_path = root / entry["meta"]["key"]
    meta = json.loads(meta_path.read_text())
    key = f"ns/ns_77046edabf/blobs/mv/colbert/{meta['gen_id']}.mvf"
    obj, sec = mv.encode(sorted(tokens.items()))
    (root / key).parent.mkdir(parents=True)
    (root / key).write_bytes(obj)
    meta["multi"] = {"colbert": mv.multi_ref(key, obj, sec)}
    meta["blobs"] = sorted(meta["blobs"] + [[key, len(obj), _xxh(obj)]], key=lambda b: b[0].encode())
    meta["format"] = 3
    if meta_edit:
        meta_edit(meta)
    raw = json.dumps(meta, indent=2).encode()
    meta_path.write_bytes(raw)
    entry["meta"] = {"key": entry["meta"]["key"], "size": len(raw), "xxh3": _xxh(raw)}
    chain.write_text(json.dumps(entry))
    return root


@pytest.fixture()
def toks():
    ns = mvs.open(COMPACTED).namespace()
    ids = sorted(ns.documents(vectors=False))[:3]
    rng = np.random.default_rng(3)
    return {i: rng.standard_normal((2 + n, 8)).astype(np.float32) for n, i in enumerate(ids)}


def test_a_generation_with_a_multi_vector_field(tmp_path, toks):
    root = _with_multi(tmp_path, toks)
    ns = mvs.open(root).namespace()
    g = current(ns)
    assert g.meta["format"] == 3
    docs = ns.documents()
    for i, t in toks.items():
        assert np.array_equal(docs[i]["vectors"]["colbert"], t)
        assert np.asarray(docs[i]["vectors"]["a"]).ndim == 1  # the dense fields still read
    # search_multi scores generation rows as the shard does: their tok8 rows.
    q = toks[sorted(toks)[1]][:2]
    hits = mvs.search_multi(root, "colbert", q, k=3)
    f = g.multi_field("colbert")
    assert [(i, s) for i, s, _ in hits] == f.search(q, k=3)
    assert hits[0][0] == sorted(toks)[1]
    r = subprocess.run([sys.executable, "-m", "mvs_format", "check", str(root)], capture_output=True, text=True)
    assert r.returncode == 0, r.stdout + r.stderr


def test_the_log_above_the_generation_replaces_tokens(tmp_path, toks):
    root = _with_multi(tmp_path, toks)
    a, b, c = sorted(toks)
    new = np.eye(8, dtype=np.float32)[:3]
    w = mvs.open(root).writer("ns_77046edabf")
    w.upsert(a, {"replaced": True}, {"colbert": new})
    w.delete(b)
    w.commit()
    hits = {i: s for i, s, _ in mvs.search_multi(root, "colbert", new, k=10)}
    assert set(hits) == {a, c}
    assert bits(hits[a]) == bits(mv.maxsim(new, new))          # a log row scores its exact floats
    f = current(mvs.open(root).namespace()).multi_field("colbert")
    assert bits(hits[c]) == bits(mv.maxsim_rows8(new, f.rows8(c), 8))   # a generation row its tok8 rows


def test_meta_format_must_match_what_the_generation_holds(tmp_path, toks):
    for edit in (lambda m: m.update(format=1), lambda m: m.update(format=4), lambda m: m.update(format=5)):
        root = _with_multi(tmp_path / str(id(edit)), toks, edit)
        with pytest.raises(MvsError) as e:
            current(mvs.open(root).namespace())
        assert e.value.code == "UnknownTag"


def test_check_finds_tok8_rows_that_disagree_with_tok32(tmp_path, toks):
    def corrupt(meta):
        r = meta["multi"]["colbert"]
        p = tmp_path / "plane" / r["obj"]["key"]
        b = bytearray(p.read_bytes())
        b[r["tok8"]["off"] + 5] ^= 0x01                              # one int8 value, digests then made to agree
        r["tok8"]["xxh3"] = _xxh(bytes(b[r["tok8"]["off"]: r["tok8"]["off"] + r["tok8"]["len"]]))
        r["obj"]["xxh3"] = _xxh(bytes(b))
        meta["blobs"] = [[k, s, r["obj"]["xxh3"] if k == r["obj"]["key"] else x] for k, s, x in meta["blobs"]]
        p.write_bytes(bytes(b))

    root = _with_multi(tmp_path, toks, corrupt)
    r = subprocess.run([sys.executable, "-m", "mvs_format", "check", str(root)], capture_output=True, text=True)
    assert r.returncode == 1 and "tok8 rows are not what its tok32 rows encode to" in r.stdout, r.stdout + r.stderr


def test_multi_vectors_in_the_log_alone(tmp_path):
    w = mvs.open(tmp_path).writer("ns_mv")
    t = {"x": np.eye(4, dtype=np.float32)[:2], "y": np.eye(4, dtype=np.float32)[2:]}
    for i, v in t.items():
        w.upsert(i, {"n": i}, {"colbert": v})
    w.commit()
    hits = mvs.search_multi(tmp_path, "colbert", t["y"], k=2)
    assert [h[0] for h in hits] == ["y", "x"] and hits[0][1] == 2.0 and hits[0][2] == {"n": "y"}
