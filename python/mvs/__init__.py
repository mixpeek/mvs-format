"""`mvs`: the import name mvs-format used before 0.2.0, kept as an alias of `mvs_format`.

`import mvs` gives the `mvs_format` package itself, and `import mvs.wal` (or any submodule) gives `mvs_format.wal`,
the same module object, so `mvs.MvsError is mvs_format.MvsError`. New code imports `mvs_format`: that name cannot clash
with another package called `mvs` in the same process.
"""

import importlib
import importlib.abc
import importlib.util
import sys

import mvs_format as _real


class _Alias(importlib.abc.MetaPathFinder, importlib.abc.Loader):
    """Answers `mvs.<sub>` with `mvs_format.<sub>`. `mvs.__main__` is left to the path finder, which runs the real file
    beside this one, so `python -m mvs` keeps working."""

    def find_spec(self, name, path=None, target=None):
        if name.startswith("mvs.") and name != "mvs.__main__":
            return importlib.util.spec_from_loader(name, self)
        return None

    def create_module(self, spec):
        module = importlib.import_module("mvs_format" + spec.name[len("mvs"):])
        spec.loader_state = module.__spec__  # the import system writes this alias spec over the module's own
        return module

    def exec_module(self, module):
        module.__spec__ = module.__spec__.loader_state


if not any(isinstance(f, _Alias) for f in sys.meta_path):
    sys.meta_path.insert(0, _Alias())

sys.modules[__name__] = _real
