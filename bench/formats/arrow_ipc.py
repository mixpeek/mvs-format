"""Arrow IPC files on S3 through pyarrow.fs.S3FileSystem. No vector index and no statistics: a scan through
pyarrow.dataset with projection and the filter pushed into the scanner, then exact cosine.

Tuning, from the Arrow docs:
- The IPC file format supports random access to record batches and reads only the projected columns'
  buffers: https://arrow.apache.org/docs/python/ipc.html#writing-and-reading-random-access-files and
  https://arrow.apache.org/docs/python/dataset.html#reading-from-cloud-storage
- Without statistics nothing can be skipped by the filter, so every scan reads `id`, the filter column and
  `emb` in full. Record batches are 16,384 rows; buffers are uncompressed so reads are zero-copy.
Commits are new files under the prefix; the dataset factory lists the prefix on every query.
"""

from __future__ import annotations

import time

import pyarrow as pa
import pyarrow.compute as pc
import pyarrow.dataset as pads
import pyarrow.fs as pafs
import pyarrow.ipc as ipc

from common import ACCESS_KEY, PROXY_URL, REGION, SECRET_KEY, exact_topk, filter_arrow, fsl_to_numpy
from formats.base import BATCH_ROWS, Format, read_base


def _fs() -> pafs.S3FileSystem:
    scheme, hostport = PROXY_URL.split("://", 1)
    return pafs.S3FileSystem(
        access_key=ACCESS_KEY,
        secret_key=SECRET_KEY,
        region=REGION,
        endpoint_override=hostport,
        scheme=scheme,
        force_virtual_addressing=False,
        check_directory_existence_before_creation=False,
        allow_bucket_creation=False,
    )


class ArrowIPC(Format):
    name = "arrow-ipc"
    exact = True

    def _write(self, reader, path: str) -> None:
        fs = _fs()
        with fs.open_output_stream(path) as out, ipc.new_file(out, reader.schema) as w:
            for b in reader:
                w.write_batch(b)

    def _build(self, dataset: str, uri: str) -> dict:
        self._write(read_base(dataset, batch_rows=BATCH_ROWS), uri[len("s3://"):] + "/part-00000.arrow")
        return {}

    def query_one(self, uri, q, k, flt, params, hydrate=False):
        ds = pads.dataset(uri[len("s3://"):], filesystem=_fs(), format="arrow")
        f = filter_arrow(flt)
        got = ds.to_table(columns=["id", "emb"], filter=f)
        ids = exact_topk(q, got.column("id").to_numpy(), fsl_to_numpy(got.column("emb")), k)
        if not hydrate:
            return ids
        if not ids:
            return []
        h = ds.to_table(columns=["id", "text"], filter=pc.field("id").isin(ids))
        text = dict(zip(h.column("id").to_pylist(), h.column("text").to_pylist()))
        return [(i, text.get(i)) for i in ids]

    def _append(self, uri, rows: pa.Table) -> dict:
        t = rows.select(["id", "emb", "label", "text"])
        self._write(pa.RecordBatchReader.from_batches(t.schema, t.to_batches(BATCH_ROWS)),
                    uri[len("s3://"):] + f"/part-{time.time_ns()}.arrow")
        return {}
