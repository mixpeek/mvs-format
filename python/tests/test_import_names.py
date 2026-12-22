"""`mvs_format` is the package; `mvs` is its pre-0.2.0 name, an alias that yields the same module objects."""

import subprocess
import sys


def run(code: str) -> str:
    r = subprocess.run([sys.executable, "-c", code], capture_output=True, text=True, timeout=120)
    assert r.returncode == 0, r.stderr
    return r.stdout.strip()


def test_the_alias_is_the_package_itself():
    assert run("import mvs, mvs_format; print(mvs is mvs_format, mvs.__name__)") == "True mvs_format"


def test_a_submodule_through_the_alias_is_the_same_module():
    out = run("import mvs.wal, mvs_format.wal, mvs_format, mvs\n"
              "print(mvs.wal is mvs_format.wal, mvs.MvsError is mvs_format.wal.MvsError,"
              " mvs_format.wal.__spec__.name, sorted(k for k in sys.modules if k.startswith('mvs.')))".replace(
                  "import mvs.wal", "import sys, mvs.wal"))
    assert out == "True True mvs_format.wal ['mvs.wal']"


def test_from_imports_through_the_alias():
    assert run("from mvs.wal import MvsError as A\nfrom mvs_format.wal import MvsError as B\nprint(A is B)") == "True"


def test_alias_first_then_package():
    assert run("import mvs.namespace\nimport mvs_format.namespace as n\nimport mvs\nprint(mvs.namespace is n)") == "True"


def test_lazy_names_keep_meaning_functions_through_the_alias():
    out = run("import mvs.table, mvs\nprint(callable(mvs.table), type(mvs.table).__name__)")
    assert out == "True function"


def test_the_package_never_imports_by_the_alias():
    """Inside the library every import is relative, so it loads under mvs_format alone, with `mvs` taken by someone else."""
    out = run("import sys, types\nsys.modules['mvs'] = types.ModuleType('mvs')\n"
              "import mvs_format, mvs_format.namespace, mvs_format.search, mvs_format.generation, mvs_format.qfilter\n"
              "print(sorted(k for k in sys.modules if k == 'mvs' or k.startswith('mvs.')))")
    assert out == "['mvs']"


def test_python_dash_m_under_both_names():
    for name in ("mvs", "mvs_format"):
        r = subprocess.run([sys.executable, "-m", name, "--help"], capture_output=True, text=True, timeout=120)
        assert r.returncode == 0 and "check" in r.stdout, (name, r.stderr)
