"""MVS through the mvs-index binary in ../index, given by $MVS_INDEX_BIN (build it with
`cargo build --release --manifest-path index/Cargo.toml`). Every query is a fresh process, so every query is a
cold reader with nothing cached. The binary reads AWS_ENDPOINT_URL and the AWS_* keys, which point at the proxy.

Two variants:
  mvs         a cold reader that knows only the namespace: it LISTs the chain and the WAL, reads the newest chain
              entry, then answers (5 round trips)
  mvs-pinned  a reader handed the version, as a client does once it has opened the namespace: 3 round trips
              (the version is resolved once, outside the measured query)
"""

from __future__ import annotations

import json
import os
import subprocess
import tempfile

import numpy as np
import pyarrow as pa
import pyarrow.parquet as pq

from common import s3_env
from formats.base import Format

NS = "bench"


def _bin() -> str:
    b = os.environ.get("MVS_INDEX_BIN")
    if not b:
        raise NotImplementedError("set MVS_INDEX_BIN to the mvs-index binary to benchmark MVS")
    return b


def _run(args: list[str]) -> str:
    env = {**os.environ, **s3_env()}
    p = subprocess.run([_bin(), *args], env=env, capture_output=True, text=True, check=False)
    if p.returncode != 0:
        raise RuntimeError(f"{args[0]} exited {p.returncode}: {p.stderr[-2000:]}")
    return p.stdout


def _rows(table: pa.Table, d: str) -> tuple[str, str]:
    """The binary's input: a float32 .npy of the vectors and a JSONL of payloads, ids as strings. `n` carries the
    integer id, which the W2 range filters use."""
    emb = table.column("emb").combine_chunks()
    v = np.asarray(emb.flatten().to_numpy(zero_copy_only=False), dtype="<f4").reshape(len(table), -1)
    vp, pp = os.path.join(d, "v.npy"), os.path.join(d, "p.jsonl")
    np.save(vp, v)
    with open(pp, "w") as f:
        for i, label, text in zip(table.column("id").to_pylist(), table.column("label").to_pylist(),
                                  table.column("text").to_pylist()):
            f.write(json.dumps({"id": str(i), "n": i, "label": label, "text": text}) + "\n")
    return vp, pp


def _filter(flt: dict | None) -> str | None:
    if flt is None:
        return None
    if flt["op"] == "eq":
        return json.dumps({"op": "eq", "field": flt["field"], "value": str(flt["value"])})
    if flt["op"] == "ge":
        field = "n" if flt["field"] == "id" else flt["field"]
        return json.dumps({"op": "range", "field": field, "gte": flt["value"]})
    raise ValueError(f"filter op {flt['op']}")


class MVS(Format):
    name = "mvs"
    exact = False
    pinned = False
    # The field's code sections: rabitq1 (1-bit) or rq4 (4-bit residual).
    codes = "rabitq1"

    def __init__(self):
        _bin()

    def _build(self, dataset: str, uri: str) -> dict:
        with tempfile.TemporaryDirectory() as d:
            vp, pp = _rows(pq.read_table(dataset, columns=["id", "emb", "label", "text"]), d)
            out = json.loads(_run(["build", "--uri", uri, "--ns", NS, "--vectors", vp, "--payloads", pp,
                                   "--keyword", "label", "--numeric", "n", "--codes", self.codes]))
        return {"clusters": out["clusters"], "objects": out["objects"]}

    def sweep(self, n: int) -> list[list[dict]]:
        # Code bytes probed (the default at 1M rows is 13.6 MB) and the rerank pool; each chain is cheapest first.
        scale = max(1.0, n / 100_000)
        if self.codes == "rq4":
            # Four bits a component: three times the bytes a cluster, a rerank pool a few times k.
            budgets = [int(b * scale) for b in (1_200_000, 2_400_000, 4_800_000, 9_600_000, 19_200_000)]
            # Larger namespaces need a larger pool at the same recall: the pools grow with the row count.
            pools = (16, 24, 32, 48) if scale <= 1 else (24, 48, 96, 192)
            return [[{"budget": b, "rerank": r} for b in budgets] for r in pools]
        budgets = [int(b * scale) for b in (400_000, 800_000, 1_600_000, 3_200_000, 6_400_000)]
        pools = (64, 128, 256) if scale <= 1 else (128, 256, 512)
        return [[{"budget": b, "rerank": r} for b in budgets] for r in pools]

    def query_one(self, uri, q, k, flt, params, hydrate=False):
        with tempfile.TemporaryDirectory() as d:
            qp = os.path.join(d, "q.npy")
            np.save(qp, np.asarray(q, dtype="<f4")[None, :])
            args = ["search", "--uri", uri, "--ns", NS, "--queries", qp, "--k", str(k)]
            f = _filter(flt)
            if f:
                args += ["--filter", f]
            for key in ("budget", "rerank"):
                if key in params:
                    args += [f"--{key}", str(params[key])]
            if hydrate:
                args += ["--hydrate"]
            if self.pinned:
                args += ["--at", self._versions[uri]]
            res = json.loads(_run(args).splitlines()[-1])
        ids = [int(h["id"]) for h in res["hits"]]
        if hydrate:
            return [(int(h["id"]), (h.get("payload") or {}).get("text")) for h in res["hits"]]
        return ids

    _versions: dict = {}

    def prepare(self, uri: str) -> None:
        """Resolve the newest version once, outside the measured queries, as a client holds it after opening."""
        if self.pinned:
            self._versions[uri] = _run(["version", "--uri", uri, "--ns", NS]).strip()

    def _append(self, uri, rows: pa.Table) -> dict:

        with tempfile.TemporaryDirectory() as d:
            vp, pp = _rows(rows, d)
            _run(["append", "--uri", uri, "--ns", NS, "--vectors", vp, "--payloads", pp, "--batch", str(len(rows))])
        return {}


class MVSPinned(MVS):
    name = "mvs-pinned"
    pinned = True


class MVSRq4(MVS):
    name = "mvs-rq4"
    codes = "rq4"


class MVSRq4Pinned(MVS):
    name = "mvs-rq4-pinned"
    codes = "rq4"
    pinned = True
