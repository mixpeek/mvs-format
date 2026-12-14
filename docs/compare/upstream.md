# Upstream watch

MVS improves as the open formats and engines around it do. Once a month, Mixpeek reads the release notes and the
format or spec changes since the last run for these projects, and logs each change that bears on MVS as **take** or
**decline**, with a reason, at the end of that project's page. A take gets an owner and a date.

| project | what we watch | log |
|---|---|---|
| Lance | file and table format, index spec, vector index types | [lance.md](lance.md#upstream-log) |
| Apache Arrow (`arrow-rs`, pyarrow, canonical extension types) | types, extension types, the C data interface | [this page](#arrow) |
| Apache Parquet (`parquet-rs`, the spec) | vector and nested encodings, page indexes | [parquet.md](parquet.md#upstream-log) |
| Apache Iceberg | table spec, deletion vectors, row lineage | [iceberg.md](iceberg.md#upstream-log) |
| Vortex | file format, encodings | [vortex.md](vortex.md#upstream-log) |
| DuckDB, DataFusion, Polars | how each reads Arrow from MVS | [this page](#engines) |

The first run was 2026-12-14, from a review of the Lance format (Mixpeek monorepo,
`research/mvs/2026-12-14-lance-thread-decisions.md`).

## Arrow

| date | change | decision |
|---|---|---|
| 2026-12-14 | `arrow.json` is a canonical extension type | **take**: JSON columns carry it, beside `mvs.encoding = json` for one minor version (`spec/sql-tables.md` section 3) |
| 2026-12-14 | `halffloat` is a first-class type, used by Lance for embeddings | **take**: `vector_dtype="float16"` reads vectors as stored, at half the memory |
| 2026-12-14 | `arrow2` is unmaintained; Polars forked it and Daft migrated off it | **take**: Rust Arrow dependencies are `arrow-rs` only, checked in CI (`scripts/check_arrow_crates.sh`) |

## Engines

| date | engine | finding | decision |
|---|---|---|---|
| 2026-12-14 | Polars 1.33 | refuses a column with an `arrow.json` extension it does not know | the Polars hand-off drops extension tags; JSON stays `utf8` with `mvs.encoding` |
| 2026-12-14 | DuckDB 1.3.1 with pyarrow 17 | reads an `arrow.json` column as `VARCHAR` | DuckDB views cast tagged columns to `JSON` |
