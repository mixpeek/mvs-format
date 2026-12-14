# MVS and Iceberg

[Apache Iceberg](https://iceberg.apache.org/spec/) is a table format: metadata files, manifests and snapshots over
data files (usually Parquet), committed through a catalog. It gives engines a table with history, schema evolution
and partitioning.

**How they relate.** Both turn many immutable objects into one consistent view at a snapshot. Iceberg does it for
analytics tables that many engines write; MVS does it for a namespace of documents, vectors and search indexes that
Mixpeek writes. MVS needs no catalog: a reader lists the namespace's chain and WAL under its prefix and pins a commit.

| | MVS | Iceberg |
|---|---|---|
| Snapshot | a generation plus the WAL commits after its frontier | a snapshot named in table metadata |
| Commit | a create-only WAL object; a conflict is the name already taken | a catalog swap of the metadata pointer |
| Catalog | none | required (REST, Hive, Glue and others) |
| Versioning of the format | a version field per object; unknown versions refused ([`spec/format-v2.md`](../../spec/format-v2.md) A.6) | an integer format version; readers refuse a higher one |
| Vector and text indexes | in the format | none |
| Writers | Mixpeek and minipeek | Spark, Flink, Trino and many more |

**When to use which.** Use Iceberg for shared analytics tables with many writers. Use MVS to read Mixpeek namespaces
in place. In December 2026 Mixpeek removed a design that copied collections into Iceberg tables: collections are read
where they are, through Arrow, so no second copy goes stale.

**What MVS took from Iceberg:** the rule that a reader refuses a format version it does not know, and integrations as
optional extras of one package.

## Upstream log

| date | change | decision |
|---|---|---|
