"""python -m mvs: look inside a plane from the shell.

    python -m mvs ls ROOT                      # namespaces, commits, collections and document counts
    python -m mvs check ROOT [--namespace ID]  # decode every commit with every check; exit 0 clean, 1 problems, 2 no data
    python -m mvs cat ROOT COLLECTION [--limit 5] [--vectors]
    python -m mvs sql ROOT "SELECT ..."        # DuckDB over every collection (pip install 'mvs-format[duckdb]')
"""

from __future__ import annotations

import argparse
import json
import sys

from . import duckdb, open, tables
from .wal import MvsError


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="python -m mvs")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for c in ("ls", "check", "cat", "sql"):
        s = sub.add_parser(c)
        s.add_argument("root")
        s.add_argument("--namespace")
        if c == "cat":
            s.add_argument("collection")
            s.add_argument("--limit", type=int, default=5)
            s.add_argument("--vectors", action="store_true")
        if c == "sql":
            s.add_argument("query")
    a = ap.parse_args(argv)
    plane = open(a.root)
    try:
        if a.cmd == "ls":
            for nid in plane.namespaces():
                ns = plane.namespace(nid)
                from .generation import current

                g = current(ns)
                ts = tables(ns)
                where = f"a generation at commit {g.frontier}, {ns.head() - g.frontier} commits above it" if g else f"{ns.head()} commits"
                print(f"{nid}: {where}; " + ", ".join(f"{k} ({t.num_rows})" for k, t in ts.items()))
            return 0
        if a.cmd == "check":
            ids = [a.namespace] if a.namespace else plane.namespaces()
            if not ids:
                print(f"no namespaces under {a.root}/ns/", file=sys.stderr)
                return 2
            bad = 0
            for nid in ids:
                ns = plane.namespace(nid)
                try:
                    h, n = ns.setsum()
                    print(f"{nid}: {ns.head()} commits, {n} ops, every check passed; WAL running setsum {h}")
                except MvsError as e:
                    bad += 1
                    print(f"{nid}: {e}")
            return 1 if bad else 0
        if a.cmd == "cat":
            t = tables(plane.namespace(a.namespace), vectors=a.vectors)[a.collection]
            for r in t.slice(0, a.limit).to_pylist():
                print(json.dumps(r, default=str))
            return 0
        if a.cmd == "sql":
            print(duckdb(a.root, a.namespace).sql(a.query))
            return 0
    except MvsError as e:
        print(str(e), file=sys.stderr)
        return 1
    return 1


if __name__ == "__main__":
    sys.exit(main())
