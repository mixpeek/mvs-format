"""Query one MVS plane from every SQL engine and compare each answer with the Python reader's.

    python sql/e2e.py PLANE [--namespace NS] [--out result.json] [--keep]

PLANE is a directory holding ns/<namespace>/ (a minipeek plane, an unpacked Mixpeek export, a conformance
namespace). The script builds the mvs-postgres image, starts it with PLANE mounted read only, and starts the engines
that reach it: a second PostgreSQL through postgres_fdw, Trino, ClickHouse and DuckDB through its postgres extension.
DuckDB in process (mvs.duckdb) reads PLANE directly. Every engine answers the same checks for every collection:

- rows: count(*)
- ids: the first 5 document ids in order
- all columns: SELECT * of 3 rows, so every column type crosses the engine
- nearest: the 5 nearest documents to one document's vector, by cosine distance, where the engine has a vector type

and each answer must equal what mvs.tables gives for the same commit. Exit 0 when every check passes, 1 when any
fails.

    python sql/e2e.py --mixpeek http://127.0.0.1:8000 --env credentials.env --namespace ns_...

reads a Mixpeek namespace instead: mvs-postgres attaches it through the API's SQL endpoint (MIXPEEK_API_KEY from the
--env file goes into the container's environment and nowhere else), the expected answers are the endpoint's own, and
the in-process DuckDB engine is skipped. Containers run with host networking on ports 15432 to 15436 and 18080 and are removed at the end unless
--keep. Needs Docker and `pip install "mvs-format[duckdb,postgres]" psycopg[binary]`.
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time
from pathlib import Path

import numpy as np

REPO = Path(__file__).resolve().parent.parent
PG_PORT, FDW_PORT, TRINO_PORT, MARIA_PORT = 15432, 15435, 18080, 13306
SPARK_IMAGE = "apache/spark:latest"
POSTGRES_JDBC = "org.postgresql:postgresql:42.7.4"
PW = "mvs-e2e"
PREFIX = "mvs-e2e-"


def sh(*cmd, check=True, input=None, quiet=False) -> str:
    r = subprocess.run(cmd, capture_output=True, text=True, input=input)
    if check and r.returncode:
        raise RuntimeError(f"{' '.join(cmd[:4])}...: {r.stderr.strip()[-800:]}")
    return r.stdout


def docker_run(name: str, *args) -> None:
    sh("docker", "rm", "-f", PREFIX + name, check=False)
    sh("docker", "run", "-d", "--name", PREFIX + name, "--network", "host", *args)


def wait(fn, what: str, timeout: float = 180):
    t0, err = time.time(), None
    while time.time() - t0 < timeout:
        try:
            return fn()
        except Exception as e:  # not up yet
            err = e
            time.sleep(2)
    raise RuntimeError(f"{what} did not come up in {timeout:.0f} s: {err}")


# --- the expected answers, from the Python reader --------------------------------------------------------------


def expected(plane: str, namespace: str | None):
    import mvs

    ns = mvs.open(plane).namespace(namespace)
    ts = mvs.tables(ns, vectors=True)
    out = {}
    for name, t in ts.items():
        ids = sorted(t.column("document_id").to_pylist())
        e = {"rows": t.num_rows, "ids": ids[:5]}
        if "_vectors" in t.column_names:
            vt = t.schema.field("_vectors").type
            dense = [f.name for f in vt if (f.metadata or {}).get(b"kind") == b"dense"]
            if dense:
                v = dense[0]
                rows = t.column("_vectors").combine_chunks().field(v).to_pylist()
                idcol = t.column("document_id").to_pylist()
                keep = [(i, r) for i, r in zip(idcol, rows) if r is not None]
                m = np.asarray([r for _, r in keep], dtype=np.float64)
                anchor_id = sorted(i for i, _ in keep)[0]
                q = m[[i for i, _ in keep].index(anchor_id)]
                d = 1 - (m @ q) / (np.linalg.norm(m, axis=1) * np.linalg.norm(q))
                order = sorted(range(len(keep)), key=lambda j: (round(float(d[j]), 6), keep[j][0]))
                e["nearest"] = {"vector": v, "anchor": anchor_id, "ids": [keep[j][0] for j in order[:5]]}
        out[name] = e
    return ns.id, out


def expected_mixpeek(api: str, namespace: str, key: str):
    import urllib.request

    def sql(q):
        req = urllib.request.Request(f"{api.rstrip('/')}/v1/namespaces/{namespace}/sql", method="POST",
                                     data=json.dumps({"query": q, "max_rows": 10000}).encode(),
                                     headers={"Authorization": f"Bearer {key}", "Content-Type": "application/json"})
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.loads(r.read())["rows"]

    out = {}
    for (t,) in sql("SELECT table_name FROM sql_tables ORDER BY 1"):
        q = '"' + t.replace('"', '""') + '"'
        out[t] = {"rows": sql(f"SELECT count(*) FROM {q}")[0][0],
                  "ids": [r[0] for r in sql(f"SELECT document_id FROM {q} ORDER BY document_id LIMIT 5")]}
    return namespace, out


def env_file(path: str) -> dict:
    out = {}
    for line in open(path):
        if "=" in line and not line.lstrip().startswith("#"):
            k, v = line.strip().split("=", 1)
            out[k] = v
    return out


# --- engines ------------------------------------------------------------------------------------------------


def start(plane: str | None, keep: bool, mixpeek: tuple[str, str, str] | None = None):
    sh("docker", "build", "-q", "-f", str(REPO / "sql/postgres/Dockerfile"), "-t", "mvs-postgres:e2e", str(REPO))
    if mixpeek:
        api, namespace, key = mixpeek
        source = ["-e", f"MIXPEEK_API={api}", "-e", f"MIXPEEK_NAMESPACES={namespace}", "-e", "MIXPEEK_API_KEY"]
        os.environ["MIXPEEK_API_KEY"] = key  # docker -e NAME passes the value from this environment, off the command line
    else:
        source = ["-e", "MVS_ROOT=/data", "-v", f"{os.path.abspath(plane)}:/data:ro"]
    docker_run("pg", "-e", f"POSTGRES_PASSWORD={PW}", "-e", f"PGPORT={PG_PORT}", "-e", f"MVS_READER_PASSWORD={PW}",
               *source, "mvs-postgres:e2e")
    docker_run("fdw", "-e", f"POSTGRES_PASSWORD={PW}", "-e", f"PGPORT={FDW_PORT}", "pgvector/pgvector:pg17")
    cfg = Path(os.environ.get("TMPDIR", "/tmp")) / f"{PREFIX}trino"
    cfg.mkdir(parents=True, exist_ok=True)
    (cfg / "mvs.properties").write_text(
        f"connector.name=postgresql\nconnection-url=jdbc:postgresql://127.0.0.1:{PG_PORT}/postgres\n"
        f"connection-user=mvs_reader\nconnection-password={PW}\n")
    (cfg / "config.properties").write_text(
        f"coordinator=true\nnode-scheduler.include-coordinator=true\nhttp-server.http.port={TRINO_PORT}\n"
        f"discovery.uri=http://localhost:{TRINO_PORT}\n")
    (cfg / "node.properties").write_text("node.environment=e2e\nnode.id=mvs-e2e\nnode.data-dir=/data/trino\n")
    docker_run("trino", *[a for f in ("mvs.properties", "config.properties", "node.properties")
                          for a in ("-v", f"{cfg / f}:/etc/trino/{'catalog/' if f == 'mvs.properties' else ''}{f}:ro")],
               "trinodb/trino:latest")
    docker_run("ch", "clickhouse/clickhouse-server:latest")
    maria = Path(os.environ.get("TMPDIR", "/tmp")) / f"{PREFIX}mariadb"
    maria.mkdir(parents=True, exist_ok=True)
    (maria / "Dockerfile").write_text(
        "FROM mariadb:11\nRUN apt-get update && apt-get install -y --no-install-recommends mariadb-plugin-connect "
        "odbc-postgresql unixodbc && rm -rf /var/lib/apt/lists/*\n")
    sh("docker", "build", "-q", "-t", "mvs-e2e-mariadb-connect", str(maria))
    docker_run("maria", "-e", f"MARIADB_ROOT_PASSWORD={PW}", "mvs-e2e-mariadb-connect", f"--port={MARIA_PORT}")


def stop():
    for n in ("pg", "fdw", "trino", "ch", "maria"):
        sh("docker", "rm", "-f", PREFIX + n, check=False)


def pg(port: int, user: str = "postgres"):
    import psycopg

    return psycopg.connect(f"host=127.0.0.1 port={port} dbname=postgres user={user} password={PW}", autocommit=True)


def ident(s: str) -> str:
    return '"' + s.replace('"', '""') + '"'


def checks_sql(schema: str, table: str, e: dict, vec_sql) -> dict:
    """{check: SQL} for one collection; vec_sql(column, anchor) gives the nearest query or None."""
    t = f"{schema}.{ident(table)}"
    q = {"rows": f"SELECT count(*) FROM {t}",
         "ids": f"SELECT document_id FROM {t} ORDER BY document_id LIMIT 5",
         "all columns": f"SELECT * FROM {t} ORDER BY document_id LIMIT 3"}
    if "nearest" in e and vec_sql:
        s = vec_sql(t, ident(e["nearest"]["vector"]), e["nearest"]["anchor"])
        if s:
            q["nearest"] = s
    return q


def pg_vec(t, col, anchor):
    a = anchor.replace("'", "''")
    return (f"SELECT document_id FROM {t} ORDER BY {col} <=> (SELECT {col} FROM {t} WHERE document_id = '{a}'), "
            f"document_id LIMIT 5")


def duck_vec(t, col, anchor):
    a = anchor.replace("'", "''")
    return (f"SELECT document_id FROM {t} ORDER BY round(array_cosine_distance({col}, (SELECT {col} FROM {t} "
            f"WHERE document_id = '{a}')), 6), document_id LIMIT 5")


def duckpg_vec(t, col, anchor):
    # DuckDB's postgres extension reads a pgvector column as text; parse it to a list to rank
    a = anchor.replace("'", "''")
    v = f"CAST({col} AS FLOAT[])"
    return (f"SELECT document_id FROM {t} ORDER BY round(list_cosine_distance({v}, (SELECT {v} FROM {t} "
            f"WHERE document_id = '{a}')), 6), document_id LIMIT 5")


def compare(check: str, got, e: dict):
    if check == "rows":
        want = e["rows"]
        got = int(got[0][0])
    elif check == "ids":
        want, got = e["ids"], [r[0] for r in got]
    elif check == "nearest":
        want, got = e["nearest"]["ids"], [r[0] for r in got]
    else:  # all columns: rows came back and every column read
        want, got = min(3, e["rows"]), len(got)
    return got == want, got, want


def run(plane: str | None, namespace: str | None, keep: bool, mixpeek: tuple[str, str, str] | None = None) -> dict:
    ns_id, exp = expected_mixpeek(*mixpeek) if mixpeek else expected(plane, namespace)
    schema = ns_id
    results: dict = {"namespace": ns_id, "source": mixpeek[0] if mixpeek else plane,
                     "collections": {k: v["rows"] for k, v in exp.items()}, "engines": {}}
    start(plane, keep, mixpeek)
    try:
        wait(lambda: pg(PG_PORT, "mvs_reader").execute("SELECT 1"), "mvs-postgres")
        wait(lambda: pg(FDW_PORT).execute("SELECT 1"), "postgres (fdw client)")
        c = pg(FDW_PORT)
        for st in ("CREATE EXTENSION IF NOT EXISTS postgres_fdw", "CREATE EXTENSION IF NOT EXISTS vector",
                   f"CREATE SERVER mvs FOREIGN DATA WRAPPER postgres_fdw OPTIONS (host '127.0.0.1', port '{PG_PORT}', dbname 'postgres')",
                   f"CREATE USER MAPPING FOR postgres SERVER mvs OPTIONS (user 'mvs_reader', password '{PW}')",
                   f"CREATE SCHEMA {ident(schema)}",
                   f"IMPORT FOREIGN SCHEMA {ident(schema)} FROM SERVER mvs INTO {ident(schema)}"):
            c.execute(st)

        def via_pg(port, user):
            conn = pg(port, user)
            return lambda q: conn.execute(q).fetchall()

        def via_trino():
            def q(sql):
                out = sh("docker", "exec", PREFIX + "trino", "trino", "--server", f"localhost:{TRINO_PORT}",
                         "--output-format", "TSV", "--execute", sql)  # its JSON writer cannot print arrays
                return [tuple(line.split("\t")) for line in out.splitlines() if line.strip()]
            wait(lambda: q("SELECT 1"), "trino")
            return q

        def via_ch():
            def q(sql):
                out = sh("docker", "exec", PREFIX + "ch", "clickhouse-client", "--format", "JSONCompactEachRow", "-q", sql)
                return [tuple(json.loads(line)) for line in out.splitlines() if line.strip()]
            wait(lambda: q("SELECT 1"), "clickhouse")
            return q

        def via_mariadb():
            # MariaDB's CONNECT engine reads each collection through ODBC (psqlODBC) from mvs-postgres. Memory=2
            # lets it sort and join; it holds one query's rows, nothing stays.
            def q(sql):
                out = sh("docker", "exec", PREFIX + "maria", "mariadb", "-uroot", f"-p{PW}", "-h127.0.0.1",
                         f"-P{MARIA_PORT}", "-N", "-B", "-e",
                         "SET SESSION sql_mode = CONCAT(@@sql_mode, ',ANSI_QUOTES'); " + sql)
                return [tuple(line.split("\t")) for line in out.splitlines() if line.strip()]
            wait(lambda: q("SELECT 1"), "mariadb")
            q("INSTALL SONAME 'ha_connect'")
            db = schema.replace("`", "")
            q(f"CREATE DATABASE IF NOT EXISTS `{db}`")
            # Columns are declared from mvs-postgres's catalog: left to discover them, CONNECT sizes every text
            # column at 1,024 characters, which overflows MariaDB's row limit on a wide collection
            kinds = {"bigint": "BIGINT", "integer": "BIGINT", "double precision": "DOUBLE", "boolean": "BOOLEAN"}
            cat = pg(PG_PORT, "mvs_reader")
            for t in exp:
                cols = cat.execute(
                    "SELECT column_name, data_type FROM information_schema.columns WHERE table_schema = %s "
                    "AND table_name = %s ORDER BY ordinal_position", [schema, t]).fetchall()
                # CONNECT takes no TEXT or BLOB, and a row's VARCHARs share MariaDB's 65,535-byte limit
                # (4 bytes a character in utf8mb4), so the text columns split about 16,000 characters
                width = max(64, min(4096, 16000 // max(1, sum(d not in kinds for _, d in cols))))
                body = ", ".join(f"`{c}` {kinds.get(d, f'VARCHAR({width})')}" for c, d in cols)
                odbc = (f"Driver=PostgreSQL Unicode;Server=127.0.0.1;Port={PG_PORT};Database=postgres;"
                        f"UID=mvs_reader;PWD={PW};")
                q(f"CREATE OR REPLACE TABLE `{db}`.`{t}` ({body}) ENGINE=CONNECT TABLE_TYPE=ODBC "
                  f"TABNAME='{schema}.{t}' OPTION_LIST='Memory=2' CONNECTION='{odbc}'")
            return q

        def via_spark():
            # Spark's JDBC source against mvs-postgres, one spark-submit per statement (the image carries the JVM)
            script = Path(os.environ.get("TMPDIR", "/tmp")) / f"{PREFIX}spark.py"
            script.write_text(
                "import sys, json\nfrom pyspark.sql import SparkSession\n"
                "s = SparkSession.builder.getOrCreate()\n"
                f"o = dict(url='jdbc:postgresql://127.0.0.1:{PG_PORT}/postgres', user='mvs_reader', password='{PW}', "
                "driver='org.postgresql.Driver')\n"
                "df = s.read.format('jdbc').options(query=sys.argv[1], **o).load()\n"
                "for r in df.collect():\n    print('ROW ' + json.dumps([str(v) for v in r]))\n")

            def q(sql):
                out = sh("docker", "run", "--rm", "--network", "host", "-e", "HOME=/tmp", "-v", f"{script}:/tmp/q.py",
                         SPARK_IMAGE, "/opt/spark/bin/spark-submit", "--conf", "spark.jars.ivy=/tmp/ivy",
                         "--packages", POSTGRES_JDBC, "/tmp/q.py", sql)
                return [tuple(json.loads(line[4:])) for line in out.splitlines() if line.startswith("ROW ")]
            return q

        def via_duckdb_pg():
            import duckdb

            d = duckdb.connect()
            d.sql("INSTALL postgres; LOAD postgres")
            d.sql(f"ATTACH 'host=127.0.0.1 port={PG_PORT} dbname=postgres user=mvs_reader password={PW}' AS pg (TYPE postgres, READ_ONLY)")
            return lambda q: d.sql(q).fetchall()

        def via_duckdb():
            import mvs

            d = mvs.duckdb(plane, namespace, vectors=True)
            return lambda q: d.sql(q).fetchall()

        ch_t = lambda t: (f"postgresql('127.0.0.1:{PG_PORT}', 'postgres', '{t}', 'mvs_reader', '{PW}', '{schema}')")
        engines = {
            "postgresql (mvs-postgres, psycopg)": (via_pg(PG_PORT, "mvs_reader"), ident(schema), pg_vec),
            "postgresql (postgres_fdw from another server)": (via_pg(FDW_PORT, "postgres"), ident(schema), pg_vec),
            "trino (postgresql connector)": (via_trino(), f'mvs."{schema}"', None),
            "clickhouse (postgresql table function)": (via_ch(), None, None),
            "mariadb (CONNECT engine over ODBC)": (via_mariadb(), ident(schema), None),
            "spark (JDBC source)": (via_spark(), ident(schema), None),
            "duckdb (postgres extension)": (via_duckdb_pg(), f'pg."{schema}"', duckpg_vec),
        }
        if not mixpeek:
            engines["duckdb (in process, mvs.duckdb)"] = (via_duckdb(), ident(schema), duck_vec)
        for engine, (q, sch, vec) in engines.items():
            res = {}
            for table, e in exp.items():
                if sch is None:  # ClickHouse names the table inside its table function
                    qs = {k: v.replace(f"None.{ident(table)}", ch_t(table))
                          for k, v in checks_sql("None", table, e, vec).items()}
                else:
                    qs = checks_sql(sch, table, e, vec)
                for check, sql in qs.items():
                    t0 = time.perf_counter()
                    try:
                        ok, got, want = compare(check, q(sql), e)
                        res[f"{table}: {check}"] = {"ok": ok, "ms": round((time.perf_counter() - t0) * 1e3, 1),
                                                    **({} if ok else {"got": got, "want": want})}
                    except Exception as ex:
                        res[f"{table}: {check}"] = {"ok": False, "error": str(ex)[-400:]}
            results["engines"][engine] = res
    finally:
        if not keep:
            stop()
    return results


def main(argv=None) -> int:
    ap = argparse.ArgumentParser()
    ap.add_argument("plane", nargs="?")
    ap.add_argument("--namespace")
    ap.add_argument("--mixpeek", help="a Mixpeek API base URL: read --namespace there through its SQL endpoint")
    ap.add_argument("--env", help="a file with MIXPEEK_API_KEY=... for --mixpeek")
    ap.add_argument("--out")
    ap.add_argument("--keep", action="store_true", help="leave the containers running")
    a = ap.parse_args(argv)
    if bool(a.plane) == bool(a.mixpeek):
        ap.error("give a PLANE, or --mixpeek with --env and --namespace")
    mixpeek = (a.mixpeek, a.namespace, env_file(a.env)["MIXPEEK_API_KEY"]) if a.mixpeek else None
    r = run(a.plane, a.namespace, a.keep, mixpeek)
    bad = 0
    for engine, res in r["engines"].items():
        fails = [k for k, v in res.items() if not v["ok"]]
        bad += len(fails)
        print(f"{'ok  ' if not fails else 'FAIL'} {engine}: {len(res) - len(fails)} of {len(res)} checks")
        for k in fails:
            print(f"       {k}: {json.dumps({x: y for x, y in res[k].items() if x != 'ok'})[:300]}")
    if a.out:
        Path(a.out).write_text(json.dumps(r, indent=1))
    return 1 if bad else 0


if __name__ == "__main__":
    sys.exit(main())
