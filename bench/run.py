"""Run the MVS benchmark workloads (see README.md) for every available format.

For each format:
  1. build      the dataset and its indexes on s3:// through the proxy, in a child process (peak RSS)
  2. sweep      each search setting on W1, W2 and W3, cold, with a small injected latency so request
                waves stay distinct; chains stop once recall@10 reaches 0.95 or stops improving late in the chain
  3. pick       per workload, the cheapest setting reaching recall@10 >= 0.90 and >= 0.95, where cost is
                the latency the sweep implies at the target link: compute time + round trips x rtt +
                bytes / bandwidth
  4. final      each pick on the full query count, once with the link shaping off and once on
  5. W4         W1 and W3 with the hits hydrated (payload `text` returned and checked)
  6. W5         ten commits of 100 rows, each followed by cold W1 queries that must see them

Results go to results/<set>-<UTC date>.json (merged with any formats already there) and a markdown table to
stdout. `--report <json>` prints the tables of an existing results file.
"""

from __future__ import annotations

import argparse
import datetime as dt
import fcntl
import gc
import json
import multiprocessing as mp
import os
import platform
import resource
import signal
import subprocess
import sys
import time
import traceback
from pathlib import Path

HERE = Path(__file__).resolve().parent
TARGETS = (0.90, 0.95)
EPS = 1e-9  # recall is a mean of tenths; 0.95 must not read as 0.9499999
W_FILTERS = [
    ("W1", "none"),
    ("W2", "head_1p"),
    ("W2", "tail_1p"),
    ("W3", "label_p50"),
    ("W3", "label_p10"),
    ("W3", "label_p1"),
    ("W3", "label_p01"),
]
PACKAGES = ["pylance", "duckdb", "pyiceberg", "vortex-data", "pyarrow", "numpy", "boto3", "aiohttp"]


# ---------------------------------------------------------------- child process build


def _build_child(name: str, dataset: str, uri: str, out) -> None:
    sys.path.insert(0, str(HERE))
    try:
        import formats

        out.send({"ok": formats.make(name).build(dataset, uri)})
    except Exception:
        out.send({"error": traceback.format_exc()})


def build_in_child(name: str, dataset: str, uri: str) -> dict:
    ctx = mp.get_context("spawn")
    a, b = ctx.Pipe(duplex=False)
    p = ctx.Process(target=_build_child, args=(name, dataset, uri, b))
    p.start()
    res = a.recv()
    p.join()
    if "error" in res:
        raise RuntimeError(res["error"])
    return res["ok"]


# ---------------------------------------------------------------- measurement


def pct(xs, p):
    import numpy as np

    return float(np.percentile(xs, p)) if xs else None


def measure(C, fmt, uri, Q, gt, flt, params, hydrate=False) -> dict:
    """Run each query cold and aggregate what the proxy saw."""
    import numpy as np

    rec, lat, gets, byts, rts, reqs, lists = [], [], [], [], [], [], []
    errors, bad_payload = 0, 0
    # A format may resolve what a client holds after opening (MVS pinned: the version), before anything is measured.
    if hasattr(fmt, "prepare"):
        fmt.prepare(uri)
    for i, q in enumerate(Q):
        C.proxy_reset()
        t0 = time.perf_counter()
        try:
            res = fmt.query_one(uri, q, 10, flt, params, hydrate=hydrate)
        except Exception as e:
            errors += 1
            if errors == 1:
                print(f"    query error: {e!r}"[:400], file=sys.stderr)
            continue
        lat.append((time.perf_counter() - t0) * 1000)
        st = C.proxy_stats()
        gc.collect()
        ids = [r[0] for r in res] if hydrate else list(res)
        if hydrate:
            bad_payload += sum(1 for i_, t in res if t != f"doc {i_}")
        truth = set(int(x) for x in gt[i][:10])
        rec.append(len(set(ids[:10]) & truth) / len(truth))
        gets.append(st["gets"])
        byts.append(st["get_bytes"])
        rts.append(st["round_trips"])
        reqs.append(st["requests"])
        lists.append(st["lists"])
    m = lambda xs: float(np.mean(xs)) if xs else None  # noqa: E731
    out = {
        "queries": len(Q),
        "errors": errors,
        "recall": m(rec),
        "gets": m(gets),
        "lists": m(lists),
        "requests": m(reqs),
        "bytes": m(byts),
        "round_trips": m(rts),
        "p50_ms": pct(lat, 50),
        "p95_ms": pct(lat, 95),
        "mean_ms": m(lat),
    }
    if hydrate:
        out["bad_payloads"] = bad_payload
    return out


def implied_ms(r: dict, sweep_rtt: float, rtt: float, mbps: float) -> float:
    if r["mean_ms"] is None:
        return float("inf")
    compute = max(0.0, r["mean_ms"] - r["round_trips"] * sweep_rtt)
    net = r["round_trips"] * rtt + (r["bytes"] / (mbps * 1e3) if mbps > 0 else 0)
    return compute + net


def sweep(C, fmt, uri, Q, gt, flt, a) -> list[dict]:
    """Walk each chain from cheap to dear. A chain stops when it reaches the top target, when its recall goes
    flat late in the chain, or when its last step already cost more than the cheapest setting known to reach
    the top target (every later step costs more still, so none of them can be a pick). The adapters list
    chains from least to most rerank; we walk them in reverse so a cheap top-target setting is found early."""
    rows: list[dict] = []
    top = max(TARGETS)
    for chain in reversed(fmt.sweep(a.rows)):
        prev = None
        for i, params in enumerate(chain):
            r = measure(C, fmt, uri, Q, gt, flt, params)
            r["params"] = params
            rows.append(r)
            print(f"    sweep {params} recall={r['recall']} rt={r['round_trips']} bytes={r['bytes']}", file=sys.stderr)
            if r["errors"] == r["queries"] or r["recall"] is None:
                break
            if r["recall"] >= top - EPS:
                break
            best = [implied_ms(x, a.sweep_rtt_ms, a.rtt_ms, a.mbps) for x in rows
                    if x["recall"] is not None and x["recall"] >= top - EPS and not x["errors"]]
            if best and implied_ms(r, a.sweep_rtt_ms, a.rtt_ms, a.mbps) > min(best):
                break
            # A flat tail: recall stopped moving over a step that at least doubled the work.
            if prev is not None and i >= 5 and r["recall"] - prev < 0.002:
                break
            prev = r["recall"]
    return rows


def pick(rows: list[dict], target: float, a) -> dict | None:
    ok = [r for r in rows if r["recall"] is not None and r["recall"] >= target - EPS and not r["errors"]]
    if not ok:
        return None
    return min(ok, key=lambda r: (implied_ms(r, a.sweep_rtt_ms, a.rtt_ms, a.mbps), r["bytes"]))["params"]


# ---------------------------------------------------------------- one format


def run_format(C, fmt, a, data) -> dict:
    import numpy as np
    import pyarrow as pa
    import pyarrow.parquet as pq

    d, Q, gt, flts, w5 = data["dir"], data["Q"], data["gt"], data["filters"], data["w5"]
    uri = f"s3://{C.BUCKET}/{a.set}/{fmt.name}"
    res: dict = {"uri": uri, "exact": fmt.exact}
    nfinal = a.scan_queries if fmt.exact else a.queries

    print(f"== {fmt.name}", file=sys.stderr)
    if a.reuse:
        res["build"] = {"reused": True, "bytes_at_rest": C.bytes_at_rest(uri)}
    else:
        C.delete_prefix(uri)
        C.proxy_config(0, 0)
        res["build"] = build_in_child(fmt.name, str(d / "base.parquet"), uri)
    print(f"  build {res['build']}", file=sys.stderr)

    res["workloads"] = {}
    for wid, fname in W_FILTERS:
        if wid not in a.workloads:
            continue
        flt, g = flts[fname], gt[f"ids_{fname}"]
        w: dict = {"workload": wid, "filter": fname}
        print(f"  {wid} {fname}", file=sys.stderr)
        if fmt.exact:
            picks = {t: {} for t in TARGETS}
        else:
            C.proxy_config(a.sweep_rtt_ms, 0)
            w["sweep"] = sweep(C, fmt, uri, Q[: a.sweep_queries], g, flt, a)
            picks = {t: pick(w["sweep"], t, a) for t in TARGETS}
            if all(p is None for p in picks.values()):
                best = max(w["sweep"], key=lambda r: r["recall"] or 0)
                picks = {"best": best["params"]}
        w["picks"] = {str(t): p for t, p in picks.items()}
        w["final"] = {}
        done = {}
        for t, params in picks.items():
            if params is None:
                w["final"][str(t)] = None
                continue
            key = json.dumps(params, sort_keys=True)
            if key not in done:
                C.proxy_config(0, 0)
                off = measure(C, fmt, uri, Q[:nfinal], g, flt, params)
                C.proxy_config(a.rtt_ms, a.mbps)
                on = measure(C, fmt, uri, Q[:nfinal], g, flt, params)
                done[key] = {"params": params, "off": off, "on": on}
                print(f"    final {params} recall={on['recall']} p50 off/on={num(off['p50_ms'], '{:.0f}')}/"
                      f"{num(on['p50_ms'], '{:.0f}')} ms errors={off['errors'] + on['errors']}", file=sys.stderr)
            w["final"][str(t)] = done[key]
        res["workloads"][f"{wid}:{fname}"] = w

    # W4: W1 and W3 with the top 10 hydrated, at the 0.95 pick (else 0.90, else the best the sweep found).
    if "W4" in a.workloads:
        res["w4"] = {}
        C.proxy_config(a.rtt_ms, a.mbps)
        for wid, fname in W_FILTERS:
            if wid not in ("W1", "W3"):
                continue
            w = res["workloads"].get(f"{wid}:{fname}")
            params = _best_params(w)
            if params is None:
                continue
            r = measure(C, fmt, uri, Q[:nfinal], gt[f"ids_{fname}"], flts[fname], params, hydrate=True)
            r["params"] = params
            res["w4"][fname] = r
            print(f"  W4 {fname} recall={r['recall']} bad_payloads={r['bad_payloads']} p50={r['p50_ms']}", file=sys.stderr)

    # W5: ten commits of 100 rows; after each, cold W1 queries aimed at the new rows.
    if "W5" in a.workloads:
        params = _best_params(res["workloads"].get("W1:none")) or {}
        rows = pq.read_table(d / "append.parquet")
        C.proxy_config(a.rtt_ms, a.mbps)
        commits, queries = [], []
        for c in range(10):
            batch = rows.filter(pa.array(rows.column("commit").to_numpy() == c))
            commits.append(fmt.append(uri, batch))
            qi = w5[f"q_{c}"]
            r = measure(C, fmt, uri, Q[qi], w5[f"gt_{c}"], None, params)
            queries.append(r)
        res["w5"] = {
            "params": params,
            "commits": commits,
            "queries": queries,
            "commit_p50_ms": pct([x["seconds"] * 1000 for x in commits], 50),
            "commit_puts": float(np.mean([x["puts"] for x in commits])),
            "commit_bytes": float(np.mean([x["bytes_written"] for x in commits])),
            "commit_round_trips": float(np.mean([x["round_trips"] for x in commits])),
            "freshness_recall": float(np.mean([x["recall"] for x in queries if x["recall"] is not None])),
            "query_p50_ms": float(np.median([x["p50_ms"] for x in queries if x["p50_ms"] is not None])),
            "query_gets": float(np.mean([x["gets"] for x in queries if x["gets"] is not None])),
        }
        print(f"  W5 freshness={res['w5']['freshness_recall']} commit p50={num(res['w5']['commit_p50_ms'], '{:.0f}')} ms",
              file=sys.stderr)
    return res


def _best_params(w):
    if not w:
        return None
    for t in ("0.95", "0.9", "best"):
        f = w["final"].get(t)
        if f:
            return f["params"]
    return None


# ---------------------------------------------------------------- tables


def mb(x):
    return "" if x is None else f"{x / 1e6:,.1f}"


def num(x, f="{:,.1f}"):
    return "" if x is None else f.format(x)


def tables(results: dict) -> str:
    cfg = results["config"]
    out = [
        f"### {results['set']} ({results['rows']:,} rows), {results['date']}",
        "",
        f"Link shaping when on: {cfg['rtt_ms']} ms first byte, {cfg['mbps']} MB/s per connection. "
        f"Queries per cell: {cfg['queries']} (indexed), {cfg['scan_queries']} (scan). Each query cold.",
        "",
        "| format | workload | target | params | recall@10 | round trips | GETs | MB read | p50 / p95 ms (off) | p50 / p95 ms (on) |",
        "|---|---|---|---|---|---|---|---|---|---|",
    ]
    for name, r in results["formats"].items():
        if "error" in r:
            out.append(f"| {name} | | | failed: {r['error'].strip().splitlines()[-1][:120]} | | | | | | |")
            continue
        for key, w in r.get("workloads", {}).items():
            groups: dict = {}
            for t, f in w["final"].items():
                if f is None:
                    best = max((s["recall"] or 0) for s in w.get("sweep", [{"recall": 0}]))
                    out.append(f"| {name} | {key} | {t} | not reached (sweep max {best:.3f}) | | | | | | |")
                    continue
                groups.setdefault(json.dumps(f["params"], sort_keys=True), []).append((t, f))
            for pk, items in groups.items():
                f = items[0][1]
                tgt = ", ".join(t for t, _ in items)
                on, off = f["on"], f["off"]
                params = "exact scan" if r["exact"] else pk.replace("|", "/")
                out.append(
                    f"| {name} | {key} | {tgt} | {params} | {num(on['recall'], '{:.3f}')} | {num(on['round_trips'])} | "
                    f"{num(on['gets'])} | {mb(on['bytes'])} | {num(off['p50_ms'], '{:,.0f}')} / {num(off['p95_ms'], '{:,.0f}')} | "
                    f"{num(on['p50_ms'], '{:,.0f}')} / {num(on['p95_ms'], '{:,.0f}')} |"
                )
        for fname, w4 in r.get("w4", {}).items():
            out.append(
                f"| {name} | W4:{fname} | hydrated | {'exact scan' if r['exact'] else json.dumps(w4['params'], sort_keys=True)} | "
                f"{num(w4['recall'], '{:.3f}')} | {num(w4['round_trips'])} | {num(w4['gets'])} | {mb(w4['bytes'])} | | "
                f"{num(w4['p50_ms'], '{:,.0f}')} / {num(w4['p95_ms'], '{:,.0f}')} |"
            )
    out += [
        "",
        "| format | storage MB | build s | build peak RSS MB | build PUTs | W5 commit p50 ms | PUTs / commit | KB / commit | commit round trips | freshness recall@10 | W5 query p50 ms | W5 query GETs |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for name, r in results["formats"].items():
        if "error" in r:
            continue
        b, w5 = r.get("build", {}), r.get("w5")
        out.append(
            f"| {name} | {mb(b.get('bytes_at_rest'))} | {num(b.get('seconds'))} | {mb(b.get('peak_rss'))} | {b.get('puts', '')} | "
            + (
                f"{num(w5['commit_p50_ms'], '{:,.0f}')} | {num(w5['commit_puts'])} | {num(w5['commit_bytes'] / 1e3)} | "
                f"{num(w5['commit_round_trips'])} | {num(w5['freshness_recall'], '{:.3f}')} | {num(w5['query_p50_ms'], '{:,.0f}')} | "
                f"{num(w5['query_gets'])} |"
                if w5
                else "| | | | | | |"
            )
        )
    return "\n".join(out)


# ---------------------------------------------------------------- main


def start_proxy(a):
    import urllib.request

    url = os.environ["MVS_BENCH_PROXY"]
    try:
        urllib.request.urlopen(url + "/__bench/stats", timeout=2).read()
        print(f"using the proxy already on {url}", file=sys.stderr)
        return None
    except Exception:
        pass
    p = subprocess.Popen(
        [sys.executable, str(HERE / "s3proxy.py"), "--listen", url.split("://")[1], "--upstream", os.environ.get(
            "MVS_BENCH_STORE", "http://127.0.0.1:9000")],
        stdout=subprocess.DEVNULL,
        stderr=open(HERE / "results" / "proxy.log", "a"),
    )
    for _ in range(50):
        try:
            urllib.request.urlopen(url + "/__bench/stats", timeout=2).read()
            return p
        except Exception:
            time.sleep(0.2)
    p.kill()
    raise RuntimeError("proxy did not start")


def versions() -> dict:
    from importlib.metadata import PackageNotFoundError, version

    out = {"python": platform.python_version(), "platform": platform.platform()}
    for p in PACKAGES:
        try:
            out[p] = version(p)
        except PackageNotFoundError:
            out[p] = None
    return out


def save(path: Path, results: dict) -> dict:
    """Merge this run's formats into the file, so separate runs on one day build one table."""
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path.with_suffix(".lock"), "w") as lk:
        fcntl.flock(lk, fcntl.LOCK_EX)
        merged = json.loads(path.read_text()) if path.exists() else {}
        formats = {**merged.get("formats", {}), **results["formats"]}
        merged = {**results, "formats": formats}
        path.write_text(json.dumps(merged, indent=1, default=str))
    return merged


def main() -> None:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("--set", default="small", choices=["small", "medium"])
    p.add_argument("--formats", default="", help="comma list; default every available format")
    p.add_argument("--workloads", default="W1,W2,W3,W4,W5")
    p.add_argument("--queries", type=int, default=50, help="queries per final cell, indexed formats")
    p.add_argument("--scan-queries", type=int, default=20, help="queries per cell, formats without an index")
    p.add_argument("--sweep-queries", type=int, default=30)
    p.add_argument("--rtt-ms", type=float, default=20.0, help="injected first-byte latency when shaping is on")
    p.add_argument("--mbps", type=float, default=100.0, help="per-connection cap in MB/s when shaping is on")
    p.add_argument("--sweep-rtt-ms", type=float, default=2.0, help="small latency during the sweep so request waves stay distinct")
    p.add_argument("--proxy-port", type=int, default=9100)
    p.add_argument("--reuse", action="store_true", help="skip the build and query what is already there (not after a W5 run)")
    p.add_argument("--report", help="print the tables of an existing results file and exit")
    a = p.parse_args()

    if a.report:
        print(tables(json.loads(Path(a.report).read_text())))
        return

    os.environ["MVS_BENCH_PROXY"] = f"http://127.0.0.1:{a.proxy_port}"
    # Thousands of cold readers in one process: some clients (PyIceberg's S3 file IO) release their sockets
    # only when collected. Raise the descriptor limit and collect after every query.
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE, (hard, hard))
    sys.path.insert(0, str(HERE))
    import numpy as np

    import common as C
    import formats

    a.workloads = set(a.workloads.split(","))
    a.rows = None
    (HERE / "results").mkdir(exist_ok=True)
    d = C.set_dir(a.set)
    meta = json.loads((d / "meta.json").read_text())
    a.rows = meta["rows"]
    data = {
        "dir": d,
        "Q": np.load(d / "queries.npy"),
        "gt": dict(np.load(d / "gt.npz")),
        "w5": dict(np.load(d / "w5.npz")),
        "filters": C.filters_for(meta["rows"]),
    }
    s3 = C.boto_client(direct=True)
    try:
        s3.create_bucket(Bucket=C.BUCKET)
    except Exception as e:
        if "BucketAlready" not in type(e).__name__ + str(e):
            raise

    proxy = start_proxy(a)
    # A plain kill should still stop the proxy we started.
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(143))
    fmts = formats.available([f for f in a.formats.split(",") if f] or None)
    date = dt.datetime.now(dt.timezone.utc).strftime("%Y-%m-%d")
    results = {
        "set": meta["set"],
        "rows": meta["rows"],
        "date": date,
        "config": {k: getattr(a, k) for k in ("rtt_ms", "mbps", "sweep_rtt_ms", "queries", "scan_queries", "sweep_queries")},
        "versions": versions(),
        "formats": {},
    }
    path = HERE / "results" / f"{a.set}-{date}.json"
    merged = results
    try:
        for fmt in fmts:
            try:
                results["formats"][fmt.name] = run_format(C, fmt, a, data)
            except Exception:
                results["formats"][fmt.name] = {"error": traceback.format_exc()}
                print(results["formats"][fmt.name]["error"], file=sys.stderr)
            merged = save(path, results)
    finally:
        if proxy:
            proxy.terminate()
            proxy.wait()
    print(tables(merged))
    print(f"\nwrote {path}", file=sys.stderr)


if __name__ == "__main__":
    main()
