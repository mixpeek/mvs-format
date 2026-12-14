# MVS and Vortex

[Vortex](https://github.com/spiraldb/vortex) is a columnar file format focused on compression and fast random access,
with cascading encodings chosen per column and an Arrow-compatible in-memory form. It ships DuckDB and DataFusion
integrations.

**How they relate.** They solve different problems. Vortex makes one file of columns as small and fast to scan as it
can; MVS keeps a live namespace of documents, vectors and indexes consistent under concurrent writes. A collection read
from MVS is an Arrow table, which Vortex's Python library writes as a Vortex file.

| | MVS | Vortex |
|---|---|---|
| Unit | a namespace prefix | one file |
| Focus | consistent reads of documents and vectors at a commit, with search | compression and scan speed |
| Vector index | yes | no |
| Compression | zstd on WAL commit bodies; payload runs are uncompressed 16 KiB pages of rows | cascading per-column encodings |
| Versioning | version fields per object, refused when unknown | editions with a writer, edition and reader compatibility matrix |

**What MVS took from Vortex:** a publish workflow on PyPI's trusted publishing, with no stored token, and the DCO
sign-off check. Planned: reading every released writer's output with the current reader on a schedule.

## Upstream log

| date | change | decision |
|---|---|---|
