# MVS and Parquet

[Parquet](https://github.com/apache/parquet-format) is the default columnar file for analytics: row groups and pages
of compressed columns, with statistics and optional bloom filters for skipping. Almost every engine reads it.

**How they relate.** MVS is a namespace layout with a log, snapshots and search indexes; Parquet is a single file
with none of those. Parquet is the format MVS exports to: every collection reads as an Arrow table, and DuckDB writes
it to Parquet with one `COPY`. [`lifecycle/check.py`](../../lifecycle/check.py) proves the round trip on production
namespaces: the Parquet files hold exactly the rows read live, and both equal the API.

| | MVS | Parquet |
|---|---|---|
| Unit | a prefix of objects for a whole namespace | one file |
| Updates | commits append; a compactor folds them | rewrite the file, or use a table format on top |
| Vector search | an index in the format | none (scan and compute distances) |
| Columnar compression | no | yes: dictionary, RLE, delta and general codecs |
| Readers | the readers in this repository, and the engines that take Arrow from them | nearly every data tool |

**When to use which.** Use Parquet when you want a portable snapshot for any analytics tool. Use MVS in place when you
need the current namespace, its vectors and its indexes, with no copy to keep in sync. Mixpeek does not keep a
Parquet copy of a namespace; an export is made when you ask for one.

## Upstream log

| date | change | decision |
|---|---|---|
