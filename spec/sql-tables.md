# MVS collections as SQL tables

Status: draft, version 0.1. This fixes what a collection stored in MVS looks like to a SQL engine that
reads it **in place**. A reader that follows it turns the objects described in
[`format-v2.md`](format-v2.md) into Arrow record batches at one commit, and never writes a copy of the
collection.

One rule checks all of it: a field Mixpeek's API exposes at `x.y` is the column `x.y` in SQL, with the
same documents behind it.

## 1. Names

- Catalog `mixpeek`, schema = the namespace name, table = the collection name.
- MVS stores collection ids, not names. A reader that has only the stored objects names each table by its
  collection id; one given Mixpeek's collection list (or minipeek's `_internal.collection_name`) uses the names.
- Table metadata carries `collection_id` and `namespace_id`, so a client can resolve a table by id
  after a rename.
- Collections whose names start with `_` or `mxp_` are system collections and are not tables.

## 2. Rows and columns

A row is one document: the payload a reader gets for its id at the pinned commit (`format-v2.md`
B.6), shaped as Mixpeek's document read returns it.

Column order: identity, customer fields, `metadata`, `_internal`, vectors, `_extra`.

| column | Arrow type | source |
|---|---|---|
| `document_id` | `utf8`, not null | top level, else `_internal.document_id` |
| `collection_id` | `utf8`, not null | top level, else `_internal.collection_id` |
| one column per top-level customer field | section 3 | the collection's output schema |
| `metadata` | `utf8` (JSON), or a `struct` when the schema declares its properties | root `metadata` |
| `_internal` | `struct` | Mixpeek-derived fields (lineage, processing, provenance), minus tenancy and access fields |
| `_vectors` | `struct`, one field per included vector index | the vector field's objects |
| `_extra` | `utf8` (JSON object) | values the declared columns cannot hold |

- `_internal` keeps the API's own paths, such as `_internal.lineage.root_object_id`. It never holds
  `internal_id`, `namespace_id` or `_acl`.
- Documents Mixpeek writes for bucket objects keep their identity only under `_internal`; the API shows it at the
  top level, and so does the table.
- The tenancy tags `_mvs_namespace` and top-level `internal_id` are not columns. The API never shows them.
- A bucket's objects are the points of its system collection (`mvs_bucket_<bucket id>`) when the writer stores
  them in the namespace, as minipeek does. Mixpeek keeps them in its own database, so its namespaces hold none.
- Vector columns: dense is `fixed_size_list<float32>[dim]`, multi-vector is
  `list<fixed_size_list<float32>[dim]>`, sparse is `struct<indices: list<int32>, values: list<float32>>`.
  Dimension, distance, model and `feature_uri` are in the field's metadata. Vectors are off unless asked
  for, because they are most of a row's bytes. A reader MAY offer `halffloat` in place of `float32` for dense and
  multi-vector values when asked (`vector_dtype="float16"` in the Python reader): exact for vectors read from a
  compacted generation, rounded for vectors read from a WAL commit, and half the memory.
- A vector read from a compacted generation has f16 precision: the generation keeps dense vectors only in its
  rerank rows, as f16 (`format-v2.md` B.3.2). A vector read from a WAL commit is the f32 the writer sent. Mixpeek's
  API returns the same f16 values for compacted documents.
- The column name is the stored vector field name (`text_extractor_v1_embedding`). Mixpeek's API may show the same
  vector under its index name (`multilingual_e5_large_instruct_v1`); the mapping lives in the namespace's
  configuration, not in the stored objects.

## 3. Type mapping

From the collection's output schema:

| schema type | Arrow type |
|---|---|
| `string`, `text` | `utf8` |
| `integer` | `int64` |
| `number`, `float` | `float64` |
| `boolean` | `bool` |
| `date` | `date32` |
| `datetime` | `timestamp[us, UTC]` |
| `object` with `properties` | `struct`, field by field |
| `object` without `properties` | `utf8` (JSON) |
| `array` with `items` | `list<items>` |
| `array` without `items` | `utf8` (JSON) |
| `image`, `audio`, `video`, `pdf`, `excel` | `utf8`, the URL the document read returns |

- **Values that do not fit.** A document can hold a field its schema does not declare, or a value of
  another type. The column is null and `_extra` holds the value under its JSON pointer
  (`{"/brand": 12, "/specs/weight": "2kg"}`). Nothing is dropped.
- **Schema changes.** The table's schema is the output schema at the pinned commit. A query never sees
  two schemas.
- **JSON text.** Every `utf8` column whose values are JSON text (`metadata`, `_extra`, an object or array
  column with no declared shape, and `_internal` when it is not a struct) carries Arrow's canonical JSON extension
  type in its field metadata (`ARROW:extension:name = arrow.json`, empty `ARROW:extension:metadata`), and also
  `mvs.encoding = json`, which readers of earlier versions look for. `mvs.encoding` is removed in the next minor
  version; a reader recognises either. Engines that refuse an extension type they do not know get the column as
  plain `utf8` with `mvs.encoding` only (Polars 1.33 refuses `arrow.json`), and DuckDB views cast it to `JSON`
  (DuckDB 1.3 reads `arrow.json` as `VARCHAR`). A string value that only looks like JSON (`"{}"`) stays a plain string in an untagged
  column, so a reader decodes exactly the tagged columns and gets the stored values back.
- **Names.** Column names are the keys exactly. A key containing `.` is one name that SQL quotes
  (`"a.b"`), never a path.

## 4. Same field, same documents

- **Reads.** A row equals the document read at the same commit.
- **Filters.** SQL predicates are exact-path: `WHERE brand = 'a'` reads the root column `brand` only.
- **Pushdown.** A reader that pushes a predicate into the postings (`format-v2.md` B.7) MUST select the
  same documents as the unpushed scan.

## 5. One commit per query

- A query pins the namespace's current commit (a generation and its WAL frontier, `format-v2.md` A.4)
  when it starts. Every scan in the query, including a join of two collections, reads that commit.
- A client may pass a commit it got earlier while that commit is retained.
- A query sees every write committed before its pin and none after.
