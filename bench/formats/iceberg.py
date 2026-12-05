"""An Iceberg table (PyIceberg, SQLite catalog, warehouse on S3 through the proxy). No vector index: a scan with
the filter pushed down, then exact cosine over the rows it returns.

Tuning, from the Iceberg and PyIceberg docs:
- Scan planning prunes data files with the manifest's per-file column bounds, and the PyArrow reader prunes
  row groups with Parquet statistics: https://py.iceberg.apache.org/api/#query-the-data and
  https://iceberg.apache.org/docs/latest/performance/ ("Data filtering").
- Rows are written in id order and `write.parquet.row-group-limit` is 16,384 rows, matching the Parquet
  adapter, so W2's id range filters prune row groups: https://iceberg.apache.org/docs/latest/configuration/#write-properties
- Projection: only `id` and `emb` are read for the search; W4 hydrates with a second scan on `id IN (...)`
  that reads `text` from the few row groups holding the winners.
- The catalog is a local SQLite file (https://py.iceberg.apache.org/configuration/#sql-catalog); every query
  loads the catalog and the table metadata again, so nothing is cached between queries.
Iceberg has no fixed-size list type, so `emb` is stored as list<float>.
"""

from __future__ import annotations

import hashlib

import pyarrow as pa
from pyiceberg.catalog.sql import SqlCatalog
from pyiceberg.expressions import EqualTo, GreaterThanOrEqual, In

from common import ACCESS_KEY, PROXY_URL, REGION, SECRET_KEY, data_root, exact_topk, fsl_to_numpy
from formats.base import Format, as_list_emb, read_base

ROW_GROUP_ROWS = 16_384
NAMESPACE = "bench"


def _catalog_path(uri: str):
    d = data_root() / "iceberg-catalogs"
    d.mkdir(parents=True, exist_ok=True)
    return d / (hashlib.sha1(uri.encode()).hexdigest()[:16] + ".db")


def _catalog(uri: str) -> SqlCatalog:
    db = _catalog_path(uri)
    return SqlCatalog(
        "bench",
        **{
            "uri": f"sqlite:///{db}",
            "warehouse": uri,
            "s3.endpoint": PROXY_URL,
            "s3.access-key-id": ACCESS_KEY,
            "s3.secret-access-key": SECRET_KEY,
            "s3.region": REGION,
            "s3.force-virtual-addressing": "false",
            "py-io-impl": "pyiceberg.io.pyarrow.PyArrowFileIO",
        },
    )


def _expr(flt):
    if flt is None:
        return None
    if flt["op"] == "ge":
        return GreaterThanOrEqual(flt["field"], flt["value"])
    if flt["op"] == "eq":
        return EqualTo(flt["field"], flt["value"])
    raise ValueError(flt)


class Iceberg(Format):
    name = "iceberg"
    exact = True

    def _build(self, dataset: str, uri: str) -> dict:
        # A build starts from an empty prefix, so it starts from an empty catalog too.
        _catalog_path(uri).unlink(missing_ok=True)
        cat = _catalog(uri)
        cat.create_namespace_if_not_exists(NAMESPACE)
        reader = read_base(dataset, batch_rows=100_000)
        schema = as_list_emb(pa.table({f.name: pa.array([], f.type) for f in reader.schema})).schema
        t = cat.create_table(
            (NAMESPACE, "docs"),
            schema=schema,
            location=f"{uri}/docs",
            properties={
                "write.parquet.row-group-limit": str(ROW_GROUP_ROWS),
                "write.parquet.compression-codec": "zstd",
                "write.target-file-size-bytes": str(512 << 20),
            },
        )
        # One commit per 100K rows keeps memory bounded on the 1M set; each is an ordinary append.
        for batch in reader:
            t.append(as_list_emb(pa.Table.from_batches([batch])))
        cat.close()
        return {}

    def query_one(self, uri, q, k, flt, params, hydrate=False):
        cat = _catalog(uri)
        try:
            return self._query(cat, q, k, flt, hydrate)
        finally:
            cat.close()  # each SqlCatalog holds an SQLAlchemy engine; unclosed ones leak file descriptors

    def _query(self, cat, q, k, flt, hydrate):
        t = cat.load_table((NAMESPACE, "docs"))
        e = _expr(flt)
        scan = t.scan(row_filter=e, selected_fields=("id", "emb")) if e is not None else t.scan(selected_fields=("id", "emb"))
        got = scan.to_arrow()
        ids = exact_topk(q, got.column("id").to_numpy(), fsl_to_numpy(got.column("emb")), k)
        if not hydrate:
            return ids
        if not ids:
            return []
        h = t.scan(row_filter=In("id", ids), selected_fields=("id", "text")).to_arrow()
        text = dict(zip(h.column("id").to_pylist(), h.column("text").to_pylist()))
        return [(i, text.get(i)) for i in ids]

    def _append(self, uri, rows: pa.Table) -> dict:
        cat = _catalog(uri)
        try:
            cat.load_table((NAMESPACE, "docs")).append(as_list_emb(rows.select(["id", "emb", "label", "text"])))
        finally:
            cat.close()
        return {}

