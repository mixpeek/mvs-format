"""python -m mvs: look inside a plane from the shell.

    python -m mvs ls ROOT                      # namespaces, commits, collections and document counts
    python -m mvs check ROOT [--namespace ID]  # decode every commit with every check; exit 0 clean, 1 problems, 2 no data
    python -m mvs cat ROOT COLLECTION [--limit 5] [--vectors]
    python -m mvs sql ROOT "SELECT ..."        # DuckDB over every collection (pip install 'mvs-format[duckdb]')
    python -m mvs lookml ROOT --out DIR [--connection mvs]   # LookML views and a model for Looker
    python -m mvs serve ROOT [--host 127.0.0.1] [--port 5433] [--password-env VAR] [--refresh SECONDS]
                                               # a Postgres-wire endpoint Looker connects to (pip install 'mvs-format[looker]')
    python -m mvs postgres ROOT [--namespace ID] [--schema NAME]
                                               # SQL that makes PostgreSQL read the namespace in place (docs/sql/postgres.md)
"""

from __future__ import annotations

import argparse
import json
import sys

from builtins import open as open_file

from . import open
from .wal import MvsError


def main(argv=None) -> int:
    ap = argparse.ArgumentParser(prog="python -m mvs")
    sub = ap.add_subparsers(dest="cmd", required=True)
    for c in ("ls", "check", "cat", "sql", "lookml", "serve", "postgres"):
        s = sub.add_parser(c)
        s.add_argument("root")
        s.add_argument("--namespace")
        if c == "cat":
            s.add_argument("collection")
            s.add_argument("--limit", type=int, default=5)
            s.add_argument("--vectors", action="store_true")
        if c == "sql":
            s.add_argument("query")
        if c == "lookml":
            s.add_argument("--out", required=True)
            s.add_argument("--connection", default="mvs")
        if c == "postgres":
            s.add_argument("--schema", help="the Postgres schema for the views (default: the namespace id)")
        if c == "serve":
            s.add_argument("--host", default="127.0.0.1")
            s.add_argument("--port", type=int, default=5433)
            s.add_argument("--password-env", help="the name of an environment variable holding the password")
            s.add_argument("--refresh", type=float, help="seconds between checks for a newer commit")
    a = ap.parse_args(argv)
    plane = open(a.root)
    try:
        if a.cmd == "ls":
            for nid in plane.namespaces():
                ns = plane.namespace(nid)
                from .generation import current

                from . import tables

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
                    from .accel import verify

                    problems = verify(ns)
                    for pr in problems:
                        print(f"{nid}: {pr}")
                    bad += bool(problems)
                except MvsError as e:
                    bad += 1
                    print(f"{nid}: {e}")
            return 1 if bad else 0
        if a.cmd == "cat":
            from . import tables

            t = tables(plane.namespace(a.namespace), vectors=a.vectors)[a.collection]
            for r in t.slice(0, a.limit).to_pylist():
                print(json.dumps(r, default=str))
            return 0
        if a.cmd == "lookml":
            import os

            from . import lookml

            for path, text in lookml(a.root, a.namespace, connection=a.connection).items():
                dest = os.path.join(a.out, path)
                os.makedirs(os.path.dirname(dest), exist_ok=True)
                with open_file(dest, "w") as f:
                    f.write(text)
                print(dest)
            return 0
        if a.cmd == "serve":
            import os

            from . import serve

            pw = os.environ.get(a.password_env) if a.password_env else None
            if a.password_env and not pw:
                print(f"{a.password_env} is not set", file=sys.stderr)
                return 2
            srv = serve(a.root, a.namespace, host=a.host, port=a.port, password=pw, refresh=a.refresh)
            ep = srv.endpoint
            print(f"Postgres wire on {a.host}:{srv.server_address[1]}: {ep.ns_id} at commit {ep.head}, "
                  + ", ".join(f"{k} ({t.num_rows})" for k, t in ep.tables.items()), flush=True)
            try:
                srv.serve_forever()
            except KeyboardInterrupt:
                pass
            return 0
        if a.cmd == "postgres":
            from .postgres import script

            sys.stdout.write(script(a.root, a.namespace, a.schema))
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
