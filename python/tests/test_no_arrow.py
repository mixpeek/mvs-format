"""pyarrow is optional: without it the reader, the writer, exact search and `python -m mvs check` work, and the
Arrow-backed names fail with an ImportError naming the extra."""

import subprocess
import sys
from pathlib import Path

C = Path(__file__).resolve().parents[2] / "conformance"

# Importing pyarrow fails, as on an install without it.
BLOCK = "import sys; sys.modules['pyarrow'] = None\n"


def run(code: str) -> subprocess.CompletedProcess:
    return subprocess.run([sys.executable, "-c", BLOCK + code], capture_output=True, text=True)


def test_reader_writer_and_search_run_without_pyarrow(tmp_path):
    r = run(f"""
import mvs
w = mvs.open({str(tmp_path)!r}).writer("ns_demo")
w.upsert("d1", {{"collection_id": "c", "title": "red sofa"}}, {{"e": [1.0, 0.0]}})
w.upsert("d2", {{"collection_id": "c", "title": "blue chair"}}, {{"e": [0.0, 1.0]}})
w.commit()
hits = mvs.search({str(tmp_path)!r}, "e", [0.9, 0.1], k=1)
print(hits[0]["document_id"] if isinstance(hits[0], dict) else hits[0])
assert "pyarrow" not in sys.modules or sys.modules["pyarrow"] is None
""")
    assert r.returncode == 0, r.stderr
    assert "d1" in r.stdout


def test_check_runs_without_pyarrow():
    root = next(p for p in (C / "valid").iterdir() if p.is_dir())
    r = run(f"import sys; from mvs.__main__ import main; sys.exit(main(['check', {str(root)!r}]))")
    assert r.returncode == 0, r.stdout + r.stderr


def test_arrow_names_name_the_extra():
    r = run("import mvs\ntry:\n    mvs.tables\nexcept ImportError as e:\n    print(e)\n")
    assert r.returncode == 0, r.stderr
    assert "mvs-format[arrow]" in r.stdout


def test_importing_a_submodule_keeps_the_function():
    r = subprocess.run([sys.executable, "-c", "import mvs.table, mvs.looker, mvs.connectors, mvs\n"
                        "assert callable(mvs.table) and callable(mvs.tables) and callable(mvs.duckdb), mvs.table\n"
                        "from mvs.table import tables\nassert tables is mvs.tables"], capture_output=True, text=True)
    assert r.returncode == 0, r.stderr
