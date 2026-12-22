"""Where a plane's objects live: a local directory, or any object store fsspec reaches (s3://, gs://, az://, hf://).

A plane root holds namespaces at `ns/<namespace id>/` (spec/format-v2.md A.2). Reads need only LIST and GET.
Writes need a create-only put (A.4.1): locally that is link(2), which refuses a name that exists; on an object store
it is the store's own precondition, which this package doesn't speak yet, so writing there is refused.
"""

from __future__ import annotations

import os
import secrets
from pathlib import Path

from .wal import MvsError


class Store:
    def __init__(self, root: str | os.PathLike):
        root = str(root)
        self.uri = root
        self.remote = "://" in root and not root.startswith("file://")
        if self.remote:
            try:
                import fsspec
            except ImportError:
                raise MvsError("Invalid", f"reading {root} needs fsspec and its driver (pip install mvs-format[cloud])") from None
            self.fs, self.base = fsspec.core.url_to_fs(root)
            self.base = self.base.rstrip("/")
        else:
            self.fs, self.base = None, str(Path(root.removeprefix("file://")).expanduser().resolve())

    def _p(self, key: str) -> str:
        return f"{self.base}/{key}" if key else self.base

    def list(self, prefix: str) -> list[str]:
        """Names directly under `prefix` (a directory-like key ending in /), in byte order."""
        p = self._p(prefix.rstrip("/"))
        try:
            if self.fs is None:
                return sorted(os.listdir(p)) if os.path.isdir(p) else []
            return sorted(x.rstrip("/").rsplit("/", 1)[-1] for x in self.fs.ls(p, detail=False))
        except FileNotFoundError:
            return []

    def get(self, key: str) -> bytes:
        try:
            if self.fs is None:
                with open(self._p(key), "rb") as f:
                    return f.read()
            return self.fs.cat_file(self._p(key))
        except FileNotFoundError:
            raise MvsError("BlockMissing", f"{key} is missing") from None

    def exists(self, key: str) -> bool:
        return os.path.exists(self._p(key)) if self.fs is None else self.fs.exists(self._p(key))

    def put_if_absent(self, key: str, data: bytes) -> bool:
        """Create `key` only if it is absent: True if this call created it, False if it was taken."""
        if self.fs is not None:
            raise MvsError("Invalid", "writing to an object store needs its create-only put; write to a local "
                                      "directory and copy it, which keeps every object as written")
        path = Path(self._p(key))
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_name(f".{path.name}.{secrets.token_hex(6)}.tmp")
        with open(tmp, "wb") as f:
            f.write(data)
            f.flush()
            os.fsync(f.fileno())
        try:
            os.link(tmp, path)
            return True
        except FileExistsError:
            return False
        finally:
            tmp.unlink(missing_ok=True)
