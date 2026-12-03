# MVS storage format

The open specification of MVS, the vector store inside [Mixpeek](https://mixpeek.com).

MVS keeps every namespace as plain objects in your own bucket: a write-ahead log, immutable generations,
payload runs, vector indexes, filter postings and BM25 files. This repository documents those objects
byte for byte, so any engine can read your data where it already is, with no export and no second copy.

Status: **draft.** The format is what MVS writes in production today (2.0-draft). It becomes 2.0 when
the changes listed in [`spec/format-v2.md`](spec/format-v2.md) Part D land and three independent readers
pass the conformance corpus.

## What's here

| path | what |
|---|---|
| [`spec/format-v2.md`](spec/format-v2.md) | the storage format: keys, commit objects and protocol, segments, indexes, postings, search |
| [`spec/sql-tables.md`](spec/sql-tables.md) | how a collection reads as a SQL table in place: rows, columns, types, one commit per query |

## Roadmap

| piece | state |
|---|---|
| Storage format spec, 2.0-draft | here |
| SQL table mapping | here, 0.1 draft |
| Python reader: a namespace prefix to Arrow, in place, so DuckDB, Polars and pandas query it with no copy | in progress |
| Conformance corpus: namespaces written by MVS, plus files every reader must refuse | in progress |
| DuckDB extension with vector search | planned |
| The 2.0 changes (Part D) and the evolution rules (Part C) | planned |

## Documentation

How Mixpeek stores your vectors and documents in your bucket:
https://mixpeek.com/docs/vector-store/storage-format

[minipeek](https://github.com/mixpeek/minipeek) is Mixpeek on your laptop: the same API and manifests, in
one process.

## Contributing

Issues and pull requests are welcome. Sign off each commit (`git commit -s`) to certify the
[Developer Certificate of Origin](https://developercertificate.org/); there is no CLA.

## License

Apache-2.0. See [LICENSE](LICENSE).
