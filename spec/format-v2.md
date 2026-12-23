# MVS storage format, version 2 (2.0-draft)

Status: draft. This is the format MVS, the vector store inside [Mixpeek](https://mixpeek.com), writes to
object storage today: every object under a namespace prefix, byte for byte, and the protocol for committing
and reading them. It was derived from the shard's code at commit `e5b01f58ff4`, and every gap against the
2.0 rules is marked "Required at 2.0". It becomes 2.0 when each of those notes is resolved and the
conformance corpus passes on three independent readers.

Two kinds of reference appear throughout:

- `Source:` lines cite the reference implementation (Mixpeek's shard, not yet public) at that commit, so a
  reviewer at Mixpeek can check each rule against the code.
- "7.5 item N" names one of the seven changes required before 2.0, listed in Part D. "Section 7.N"
  elsewhere names a section of Mixpeek's internal format plan; the rule it supports is restated where it is
  cited.

The v1 snapshot format (`MSF-SPEC.md` below) is the format MVS wrote before v2; its spec is not yet
published here.

## How to read this document

- **Part A** covers what a reader needs to find and trust objects under one namespace prefix: keys, `meta.json`,
  WAL commit objects, the chain and generations, the commit protocol, digests and versioning.
- **Part B** covers the bytes of every segment and index object a generation lists, the RaBitQ quantizer, postings
  and the search procedure.
- **Part C** is the evolution rules that bind 2.0 and every later version.
- **Part D** is the status of each 2.0 requirement, and **Part E** the open questions a second implementer would
  otherwise have to guess.

MUST, MUST NOT and SHOULD appear only where the code enforces or relies on the behaviour. Each normative subsection
ends with a `Source:` line giving `file:line` at `e5b01f58ff4`; paths are relative to `server/mvs/shard-rs/src/`
unless they start with `server/`. "Format 2.0-draft behaviour" marks what the code does today where it falls short
of a rule, and a **Required at 2.0** note names the rule. Nothing marked "Required at 2.0" exists in the code.

Inside each part, "section N" means that part's section (A.N or B.N).

## Part A. Namespace layout, commit objects and the commit protocol

### A.1 Scope and identity

An MVS v2 dataset is one store (an S3-dialect bucket, or GCS through its JSON
API) under a plane prefix. Each namespace is a key prefix inside it. The
namespace is the unit of storage, commit, compaction and caching. There is no
shard level in v2 keys, which is the first visible difference from v1
(`MSF-SPEC.md` section 2, `mvs/snapshots/<ns>/<shard>/...`).

A namespace's state is one current generation (immutable segment objects
listed in a `meta.json`) plus the WAL commits above that generation's
frontier. A reader resolves the current generation through the chain, reads
the tail of commits past its frontier, and answers from both.

Format 2.0-draft behaviour: format identity is spread across objects. The WAL
commit object carries magic `MVS2WAL1` and a u16 version; `meta.json` carries
an integer `format`; the chain entry carries no version. There is no object
that names the family and version for a whole prefix.

> **Required at 2.0** (7.5, extension point "A root `FORMAT` marker"): a root
> marker naming the format family and version, so a tool tells v1 from v2
> without guessing.

Source: `v2/mod.rs:1-27`; `v2/keys.rs:1-14`; `v2/write/frame.rs:61-62`;
`v2/segment/meta.rs:14-22,340-353`.

### A.2 The tree

#### A.2.1 Plane prefix

All keys in this document are relative to the store root that the store
adapter prepends. For S3 that is `MVS_S3_PREFIX` (default `mvs`); for a URL
target it is the `<prefix>` of `s3://<bucket>/<prefix>` or
`gs://<bucket>/<prefix>`. A reader MUST resolve keys relative to the same
root the writer used; nothing in the stored bytes records it.

Source: `v2/keys.rs:4-6`; `v2/write/store.rs:131-144,687-700`;
`v2/segment/store.rs:217-223`.

#### A.2.2 Key families

For namespace id `N` and `P = ns/N`:

```
pods/<writer uid:032x>.json                      pod record (plane root, outside every namespace)
probe/create-only/<uuid simple>.probe             boot-time create-only proof, deleted after use

P/exists.json                                     existence record, create-only
P/branch.json                                     branch record, create-only (forks only)
P/wal/<desc(commit)>.wal                          WAL commit object, create-only
P/chain/<desc(gen_seq)>.json                      chain entry, create-only
P/gen/<gen_id>/meta.json                          generation descriptor, create-only
P/gen/<gen_id>/rr/<field>/head.bin                vector head (MVS_RRH1, part 2)
P/gen/<gen_id>/rr/<field>/fine.bin                fine rows of a two-level head (part 2)
P/gen/<gen_id>/rr/<field>/attr/<attr>.dir         keyword postings directory (MVS_RRD1, part 2)
P/gen/<gen_id>/rr/<field>/attr/<attr>.qdir        code-copy directory or code-column page table (B.7.9), optional
P/gen/<gen_id>/rr/<field>/num/<attr>.foot         copy of a numeric postings footer (B.7.9), optional
P/blobs/rr/<field>/<pid:06>-<gen_id>.blk          cluster object (MVS_RRC2, part 2)
P/blobs/rr/<field>/attr/<attr>-<gen_id>.bin       postings body (MVS_RRK1 and others, part 2)
P/blobs/rr/<field>/num/<attr>-<gen_id>.bin        numeric postings (MVS_RRN1, part 2)
P/blobs/rr/<field>/attr/<attr>-<gen_id>.qcp       code copies or code column body (B.7.9), optional
P/blobs/rr/<field>/delta/<pid:06>-<gen_id>.rrx    delta sidecar (MVS_RRX1, part 2)
P/blobs/bm25/<field>/<gen_id>/<file>              one tantivy file (part 2)
P/blobs/mv/<field>/<gen_id>.mvf                   multi-vector field object (MVS_MVF1, B.10)
P/blobs/pay/<level>-<gen_id>[.<part>].pst         payload run (MVS_PST2, part 2)
P/blobs/ids/<level>-<gen_id>[.<part>].idx         id-index run (MVS_IDX1, part 2)
P/derived/sys/<stem>/f<F>-k<K>[-d<D>]/<NNNN>.six    system-field index part (MVS_IDX1, section 2.5)
P/derived/sys/<stem>/f<F>-k<K>[-d<D>]/sibling.json system-field index manifest (section 2.5)
P/compactor.lease/<epoch:020>.json                compactor lease epoch, create-only
P/convert/base-plan.json                          converter progress, create-only
P/convert/base-done.json                          converter progress, create-only
P/convert/intent/<commit:020>.json                converter progress, create-only
```

`<pid:06>` is the partition id zero-padded to at least 6 digits.
`[.<part>]` is omitted for part 0 and is the decimal part number otherwise.
`<level>` is the decimal run level with no padding.

Everything under `P/gen/<gen_id>/` is written by one generation. Everything
under `P/blobs/` is written once and may be named by later generations
("carried"). Every blob key embeds the id of the generation that first wrote
it. One `P/gen/<gen_id>/` member is carried too: a keyword postings
directory (`attr/<attr>.dir`) whose part a later generation carries unchanged
is named by that generation in place, under the directory of the generation
that wrote it, and is not copied. A reader MUST take every member's key from
`meta.json`, never derive it from the generation id. A reader MAY read a
member at the key its own generation id names in the same round trip as
`meta.json`, to save one, provided it then checks those bytes against
`meta.json`'s reference and, when they differ or the key is absent, reads the
member at the referenced key instead. A collector MUST keep a
generation's directory while any retained generation, of this namespace or
of a branch, names a key in it.

Everything under `P/derived/` is derived from one object under `P/blobs/`
and is named by no generation (section 2.5).

Readers MUST skip a key under `P/wal/` or `P/chain/` that does not parse as
that family's name (section 2.4); such a key is never read as a commit or a
chain entry.

`dirty/<N>` is named in a doc comment on `NamespaceId` and in the design's
rejected marker scheme. No code writes or reads it. Implementations MUST NOT
depend on it.

Source: `v2/keys.rs:31-148,200-294`; `v2/write/lease.rs:7-13,40-48`;
`v2/write/store.rs:989-993`; `v2/types.rs:22-23`;
Mixpeek's object-storage design (internal) sections 1.4
and 1.8.

#### A.2.3 Escaping

Three rules, one per kind of name.

1. **Namespace id.** Used verbatim in keys. It MUST match
   `[A-Za-z0-9_-]{1,128}`. The id is validated on construction and on JSON
   decode, so no stored object and no request can carry another. No escaping
   is applied.
2. **Field, attribute and BM25 file names** pass through `field_segment`,
   which makes one key segment:
   - bytes `A-Z a-z 0-9 _ - .` are kept;
   - every other byte becomes `%` plus two lowercase hex digits;
   - a name that is empty or made only of `.` bytes becomes each byte as
     `%hh`, then a literal `%00` (so `""` is `%00`, `".."` is `%2e%2e%00`).
3. **Numbers and generation ids** use fixed alphabets (decimal digits; `g-`,
   digits, `-`, lowercase hex) and need no escaping.

Format 2.0-draft behaviour: keys stored inside objects (`ObjRef.key`,
`BlockRef.key`, the `blobs` list, keys inside heads and runs) are absolute
from the plane prefix and begin with `ns/N/`. Copying or renaming a namespace
changes those keys and so the digests of every object that holds them. A
branch (section 3.5) avoids the copy by naming its ancestor's keys directly.

> **Required at 2.0** (7.5 item 4, "Relative blob keys"): keys relative to
> the namespace root, and an escaped namespace id. The code restricts the id
> alphabet instead of escaping it; 7.5 asks for both.

Source: `v2/types.rs:22-96`; `v2/keys.rs:154-172`; `v2/keys.rs:394-408`
(test vectors); `v2/segment/meta.rs:282-290`.

#### A.2.4 Numbered names and ordering (A2)

Chain entries, WAL commits and generation ids name their number
newest-first:

```
desc(n) = decimal(u64::MAX - n), zero-padded to exactly 20 digits
```

`undesc` accepts exactly 20 ASCII digits whose value is at most `u64::MAX`,
and returns `u64::MAX - value`. Anything else does not parse. Because every
name is the same width, byte-lexicographic order of keys is descending order
of `n`. A LIST of one key under `P/wal/` or `P/chain/` returns the newest
entry. Each number has exactly one key, so create-only puts fence as they did
with ascending names. Ascending names were never stored on v2 and no reader
accepts them.

A generation id is `g-<desc(frontier)>-<uid:08x>`: the generation's frontier
in desc form, then a 32-bit writer uid as 8 lowercase hex digits. Under
`P/gen/` generation directories list newest frontier first. No reader relies
on that order; the chain decides which generation is current.

Families that keep ascending names: `compactor.lease/<epoch:020>.json` and
`convert/intent/<commit:020>.json` (plain `{:020}`).

Readers that need "newest" MUST rely on the store returning keys in byte
order. The shard's lister checks that the keys it got are strictly
increasing and falls back to a full LIST and sort when they are not. The `fs`
backend lists in directory order and is always read whole and sorted.

A2 landed as `872e75fe203` (authored 2026-10-23, committed to main
2026-10-25 15:52 -0400). The freeze audit
(`server/mvs/notes/2026-10-25-v2-format-freeze-audit.md`, committed 11:14 the
same day) predates it and reports it as unlanded.

Source: `v2/keys.rs:8-29,59-93,144-148,179-193,366-377`;
`v2/write/store.rs:611-653`; `v2/read/resolve.rs:98-122`.

#### A.2.5 Derived objects

Status: added 2026-11-25 with the system-field index
(`server/mvs/notes/2026-11-25-v2-system-field-index.md`), landed as
182668d69a, with the in-place repair as 08c2bf8211.

`P/derived/` holds objects a pod computes from one object under `P/blobs/`
to answer reads faster. Rules for the family:

- No `meta.json` names a derived object, and none is in `blobs`. I16, the
  current-generation members check and every other rule in A.7 cover
  `blobs/` only and do not read `derived/`.
- A derived object is computed from exactly one source object, named by the
  source's key, and the parameters its directory name records. For a
  parameter recorded as a hash, the manifest lists what was hashed. A build
  that changes the format or any parameter writes to a new directory.
- Writes are create-only. Every pod that builds from the same source writes
  the same bytes. A build never replaces a manifest it finds. When a manifest
  is there and a part it lists is gone, the build writes that part again
  under it, and the part must match the manifest's size, xxh3 and rows.
- A reader uses nothing under a directory until its manifest has been checked
  against the source's key and xxh3, and checks each part against the
  manifest's xxh3. A directory with no manifest, or a manifest that fails
  either check, is ignored, and the read answers from the source objects.
- Deleting any derived object is safe at any time, in any order. The next
  read that wants it answers from the source objects and asks for a build,
  which writes what is missing, under the manifest if it is still there. A
  part present with other bytes (another size, or its size with a failing
  checksum) is not repaired: that source answers from the slower path until
  the directory is deleted. Answers stay correct either way.
- A janitor that deletes a source object first deletes the derived
  directories built from it, each manifest before its parts, then the source.
  It deletes none of them sooner, since a read on an older retained
  generation can still use them. Deleting the manifest first keeps a reader
  from rebuilding parts under it while they go. A crash part way leaves the
  source for the next pass, which deletes it the same way. v2 has no janitor
  yet; the crash, restart and older-generation tests come with its port.
- A reader that does not know `derived/` loses nothing, since every answer
  is available from the generation's own objects. An outside reader may
  ignore the family.
- A branch reads its source's derived objects, because the directory is
  built from the source object's own key, which carries its namespace
  prefix.

One derivation exists today:

| Directory | Source | Contents |
|---|---|---|
| `P/derived/sys/<stem>/f<F>-k<K>[-c2][-d<D>]/` | the payload run `P/blobs/pay/<stem>.pst`, and for formats 2 and 4 the declared set | `<NNNN>.six`: sorted keys over the run's rows for the system paths and the declared ones, in the id run format (`MVS_IDX1`), at most `K` keys a part. `sibling.json`: the manifest, written last, with the run's key and xxh3, its paths, live and speaks counts, a per-path census, on format 2 the per-path counts of rows holding a text no key carries (`facet_unkeyed`, `range_unkeyed`), and each part's run reference, ending in `#xxh3 <16 hex>` over the JSON |

`F` is the sibling format: 1 for the system paths alone, 2 when the namespace
declares paths in `postings-fields.json`, and 3 and 4 for formats 1 and 2 with
`_internal.lineage.root_object_id` indexed last, after the declared paths, as
a system path is (strings only). Root last keeps every other path's ordinal,
so a format 3 sibling holds format 1's keys byte for byte plus the root
path's, and format 4 holds format 2's the same way. A publish writes formats
3 and 4 only; a read takes a run's format 3 or 4 sibling, else its format 1 or
2 one, and reads the root path's keys only when every run's sibling holds
them. `K` is the keys per part (262,144). `D`, on formats 2 and 4, is the xxh3
of the declared set joined by newlines, as 16 hex digits, so a changed
declaration writes a new directory. The key encoding, the token classes, the
census and the liveness rule are in the note above (its sections 2, 10 and
11).

`-c2` marks a key-cut sibling (the note's section 12; landed with the key
cut, 91aad973f4). It holds the same keys as the row-cut sibling of the same
run, which has no `-c2`, sorted across the whole run and cut every `K` keys,
so a value's keys fall in one part, or two at a cut. Its manifest is the
row-cut one's plus `cut: 2` and its own parts. A reader refuses a key-cut
manifest whose parts are not sorted and disjoint by their first and last
keys, and a key-cut part's `first_row` and `last_row` are 0. A reader takes a
run's key-cut sibling when there is one, else its row-cut one. A run whose
row-cut sibling has one part gets no key-cut copy, since that part is already
sorted. Once a key-cut sibling is whole and its counts, census, unkeyed
counts, key total and first and last keys equal the row-cut one's, the
row-cut directory may be deleted, manifest first. Every pod does that since
11-29, once every pod in the pool read key-cut; until then it took
`MVS_V2_SYSIDX_RETIRE_ROW_CUT`.

Source: `v2/segment/sysidx.rs` (`sibling_dir`, `manifest_key`, `part_key`,
`manifest_of`).

### A.3 Objects

#### A.3.1 meta.json (v2 generation descriptor)

`P/gen/<gen_id>/meta.json`, written once by the generation's writer, UTF-8
JSON. The writer emits pretty-printed JSON; a reader MUST NOT depend on
whitespace, since the chain entry's digest covers the exact bytes and only
equality of bytes is checked.

Top-level fields (`GenerationMeta`):

| field | JSON type | meaning |
|---|---|---|
| format | integer | 1: every key under this namespace's prefix. 2: a branch generation that may name keys under an ancestor's prefix. 3: a generation with at least one multi-vector field. 4: both |
| namespace | string | namespace id (section 2.3 rule 1) |
| gen_id | string | this generation's id (section 2.4) |
| frontier | integer | highest WAL commit number folded in |
| prev | string or null | the base generation's id; null for the namespace's first |
| fields | object | vector field name to `FieldMeta` |
| payload_runs | array | `RunRef`, lookup order newest frontier first |
| id_runs | array | `RunRef`, same order |
| postings | object | payload field name to `{ "parts": { vector field: PostingsPart } }` |
| bm25 | object | BM25 field name to `{ "files": [[tantivy name, ObjRef]], "docs": integer, "analyzer": string }`. `analyzer` is optional and absent for the default analyzer, so a generation with only default fields keeps its bytes; the one known value is `"english"` (B.8). An unknown value refuses that field's BM25 reads and folds |
| multi | object | multi-vector field name to `MultiRef` (B.10.1); absent when the generation has none, so a generation without one keeps its bytes |
| bm25_declared | object | the text fields declared for this generation, each mapped to `null` when `bm25` has its index, or to the reason it has none (`"deferred"`, `"failed"`, `"stopped_watermark"`, `"stopped_rebuild"`, `"stopped_disk"`, `"stopped_time"`; a reader treats any other string the same way). Present only when at least one has none, so a generation with every declared field indexed keeps its bytes |
| blobs | array | every blob this generation names, as `[key, size, xxh3]`, sorted by key bytes, unique |
| counts | object | `{ "rows": integer, "per_field": { field: integer } }` live rows |
| wal_setsum | string | A1 running setsum at `frontier`, 64 hex (section 5.2); empty only before A1 |
| wal_ops | integer | ops that sum covers |
| ancestors | array | `Ancestor` records, nearest first; absent when empty |

`ObjRef` is `{ "key": string, "size": integer, "xxh3": integer }`: one whole
object with its byte length and the xxh3-64 of all its bytes. `BlockRef`
is `{ "key", "off", "len", "xxh3" }`: one byte range and the xxh3-64 of those
bytes. Both carry the digest as a JSON integer (u64).

`Ancestor` is `{ "namespace": string, "gen_id": string (omitted when none),
"position": integer }`.

`FieldMeta` (one vector field):

| field | JSON type | meaning |
|---|---|---|
| ordinal | integer (u16) | stable across generations; id-index rows name the field by it |
| dim | integer (u32) | dimension |
| metric | integer (u32) | metric code (part 2) |
| tags | object | technique tags, string to string (section 6.1) |
| head | ObjRef | the head object |
| fine | ObjRef | fine rows of a two-level head; absent otherwise |
| objects | integer | cluster objects placed |
| clusters | integer | sub-clusters in the head |
| rows | integer | live rows (stored minus tombstoned) |
| code_budget | integer | default code bytes a cold query probes; absent when unset |
| deltas | object | base partition id (as a string key) to an array of `DeltaRef`, oldest first; absent when empty |

`DeltaRef` is `{ "pid": integer or null, "sidecar": ObjRef, "rows", "dead" }`.
`RunRef` is `{ "kind": "payload" | "ids", "level", "frontier", "obj": ObjRef,
"footer": BlockRef, "pages", "rows", "first_id", "last_id" }`.
`PostingsPart` is `{ "kind": "keyword" | "numeric" | "presence" | "datetime"
| "tokens", "dir"?: ObjRef, "body": ObjRef, "footer"?: BlockRef, "values",
"census"?, "opaque"?: [string], "complete"?: bool, "copies"?: CopiesRef }`.
`CopiesRef` is `{ "dir": ObjRef, "body": ObjRef, "values": integer, "rows": integer }`, the optional
objects of B.7.9; a reader that ignores it answers the same through the row sets and pages. The objects these name
are part 2's.

Rules a reader applies, as the code does:

- A reader MUST refuse `format` values other than 1, 2, 3 and 4.
- A reader MUST refuse a document whose `format` is not
  `1 + (ancestors non-empty) + 2 * (multi non-empty)`. Formats 2 and 4 are
  exactly "has ancestors", 3 and 4 exactly "has a multi-vector field". A
  reader that predates multi-vector fields refuses formats 3 and 4: serving
  one would answer a multi-vector search from the log alone, and compacting
  one would drop the field's tokens.
- A reader MUST check the bytes against the chain entry's `meta` ObjRef
  (size and xxh3) before decoding.
- A writer MUST list in `blobs` every key under `blobs/` the generation
  names, written or carried, with the size and digest recorded when it was
  written. Keys under `gen/<gen_id>/` (head, fine rows, keyword directories,
  `meta.json` itself) are not in `blobs`.
- A key in `blobs` MUST lie under this namespace's `blobs/` prefix or under a
  listed ancestor's.
- `wal_setsum`/`wal_ops` default to empty/0 when absent; an empty
  `wal_setsum` means "written before A1" and records no sum.

Format 2.0-draft behaviour: unknown JSON fields are ignored on decode (no
`deny_unknown_fields` anywhere in v2 or `rangeread`). A field added by a newer
writer is dropped by an older reader without error. This has happened once:
`FieldMeta.deltas` was added with `#[serde(default)]`, and a reader built
before it would treat delta objects as ordinary partitions and return
superseded rows. The `format` integer is the only gate. It moved to 2 for
branches and to 3 and 4 for multi-vector fields.

> **Required at 2.0** (7.5 item 1, "Feature gating"): `required_features`
> and `optional_features` in `meta.json`, checked before any other field is
> decoded, with an unknown required feature refused by a typed error that
> names it (7.5 evolution rule 2).

> **Required at 2.0** (7.5 item 2, "Schema in durable data"): `FieldMeta`
> carries dim and metric, but they come from compactor configuration and the
> first vector, since the WAL has no schema op (section 3.3.4). 7.5 asks for
> field name, kind, dimension, metric and id type in durable data.

> **Required at 2.0** (7.5 extension point "An encryption slot"):
> `encryption` in meta and a `key_id` per object reference, with 0 reserved
> for unknown. Neither exists.

Source: `v2/segment/meta.rs:14-46,48-73,88-121,123-168,218-270,272-317`
(at `09443f53cd6`, `meta.rs:24-30,231-276,333-339,384-432` for formats 3 and
4 and `multi`);
`v2/segment/writer.rs:184-209,1101-1146`; `v2/segment/fsck.rs:164-203`;
`v2/setsum.rs:167-176`.

#### A.3.2 How v2 meta.json differs from v1 meta.json

Both files are named `meta.json` and both have a `format` key. A tool can tell
them apart by the JSON type of `format` and by the path.

| | v1 (`MSF-SPEC.md` 3.1) | v2 (this section) |
|---|---|---|
| path | `mvs/snapshots/<ns>/<shard>/latest/meta.json` and `versions/<id>/meta.json` | `ns/<ns>/gen/<gen_id>/meta.json` |
| `format` | string `"lire_rs_v1"` | integer 1 to 4 |
| describes | one snapshot of one shard | one generation of one namespace |
| identity keys | `namespace_id`, `shard_id`, `snapshot_id` | `namespace`, `gen_id`, `prev`, `frontier` |
| members | implied by fixed paths; optional per-member digest footer | every blob listed with size and xxh3; heads by ObjRef |
| WAL floor | `last_compacted_seq` in an open `extra` map | `frontier`, plus `wal_setsum`/`wal_ops` |
| mutability | `latest/` is rewritten | create-only, never rewritten |
| commit point | the serving chain (MSF 3.9) | the v2 chain entry (section 3.4) |

A reader of one family MUST refuse the other family's `meta.json`: the v2
decoder fails on a string `format` because the field is typed `u32`, and
MSF-SPEC requires v1 readers to refuse unknown `format` values.

Source: `MSF-SPEC.md:14-27,33-64,72-104`;
`v2/segment/meta.rs:240-243,302-317`.

#### A.3.3 WAL commit objects

`P/wal/<desc(n)>.wal`, created with a create-only put. One object is one
commit: a group of ops at commit number `n`. Commit numbers are dense from 1;
0 means "nothing committed" and is never a commit's number. All integers are
little-endian.

##### A.3.3.1 Layout

Header, 64 bytes:

| offset | size | type | meaning |
|---|---|---|---|
| 0 | 8 | bytes | magic `MVS2WAL1` |
| 8 | 2 | u16 LE | version, MUST be 1 |
| 10 | 2 | u16 LE | flags (section 3.3.3) |
| 12 | 8 | u64 LE | commit number `n` this object claims |
| 20 | 16 | bytes | writer uid |
| 36 | 8 | u64 LE | nonce, random per encode |
| 44 | 8 | u64 LE | created, ms since the Unix epoch, writer's clock |
| 52 | 4 | u32 LE | op count |
| 56 | 8 | u64 LE | stored body length in bytes |

Stored body: `stored body length` bytes, either the raw op frames, or a zstd
encoding of them (section 3.3.3).

Footer, 16 bytes:

| offset from end | size | type | meaning |
|---|---|---|---|
| -16 | 8 | u64 LE | xxh3-64 (seed 0) of the header and stored body, all bytes before the footer |
| -8 | 8 | bytes | magic `MVS2WAL1` |

Op frame, repeated `op count` times in the decoded body:

| offset | size | type | meaning |
|---|---|---|---|
| 0 | 4 | u32 LE | `len | 0x8000_0000`; `len` = 1 + payload length; bit 31 (the CRC flag) MUST be set |
| 4 | 4 | u32 LE | CRC-32 (IEEE, `crc32fast`) over the kind byte and the payload |
| 8 | 1 | u8 | op kind (section 3.3.4) |
| 9 | len - 1 | bytes | msgpack payload |

The writer uid of a serving pod is its instance name's 16 bytes when the name
is a UUID, otherwise the big-endian xxh3-128 of the name. It identifies the
pod; it carries no integrity meaning.

A reader decoding a commit object MUST, in this order:

1. refuse an object shorter than 80 bytes;
2. refuse unless both the first and last 8 bytes are the magic;
3. refuse a version other than 1;
4. refuse when the footer xxh3 does not match;
5. refuse when 64 + stored body length differs from the footer offset;
6. decode the body per the flags;
7. for each of `op count` frames, refuse a frame whose CRC flag is clear,
   whose `len` is 0, that runs past the body, or whose CRC does not match;
8. refuse an op kind outside 1 to 5;
9. refuse bytes left over after the last frame;
10. refuse when the header's commit number differs from the number in the
    key it was read from.

The sequence number of op `i` (0-based) in commit `n` is
`seq = n << 24 | i`. A writer MUST NOT put more than `2^24 - 1` ops in one
commit. Seqs are dense within a commit and increase across commits.

The commit object does not record its namespace. A copy under another
namespace's `wal/` decodes the same way; forks use this (section 3.5).

Source: `v2/write/frame.rs:3-22,49-50,61-84,410-483,603-671,695-758`;
`v2/write/commit_log.rs:1441-1484`; `v2/route/pods.rs:32-39`;
`reader/src/v2.rs` (the independent reader, all ten checks).

##### A.3.3.2 Op payloads (msgpack)

Payloads are written by `rmp_serde::to_vec` (rmp-serde 1.3.1). That encoding
is positional: a struct is a msgpack array of its fields in declaration
order; an enum variant is a one-entry map from the variant name (a msgpack
string) to its content; a unit variant is the variant name as a string;
`Option::None` is nil. Three wrappers carry raw bytes as msgpack `bin`:

- `RawF32`: f32 values, each 4 bytes little-endian, concatenated. A reader
  MUST refuse a length that is not a multiple of 4.
- `JsonBin`: UTF-8 JSON text (serde_json, `float_roundtrip`).
- The 16-byte op id in a call record.

| kind | op | payload (msgpack, positional) |
|---|---|---|
| 1 | Upsert | `[id: str, vectors: [[name: str, WireVec], ...], payload: bin(JSON value)]` |
| 2 | Patch | `[id: str, set: bin(JSON object), unset: [str, ...]]` |
| 3 | Delete | `[id: str]` |
| 4 | DeleteByFilter | `[filter: bin(JSON, the API's filter verbatim)]` |
| 5 | DeleteNamespace | empty payload (the frame is the kind byte alone) |

`WireVec` is one of:

- `{"Dense": bin(RawF32)}`
- `{"Sparse": [indices: [u32, ...], values: bin(RawF32)]}`
- `{"Multi": [bin(RawF32), ...]}` (one entry per token; once compacted, the
  field's `MVS_MVF1` object, B.10)

Semantics fixed by the code (`v2/write/apply.rs`, the one fold the tail, the
reads and the compactor share):

- An Upsert of an absent id stores the row as given. An Upsert of a stored row
  merges into it: the payload becomes `{**old, **new}` when both are JSON
  objects, else the new payload; vectors merge by name, so a vector field the
  Upsert leaves out keeps its stored value.
- A Patch sets top-level keys, then removes top-level keys. `unset` names keys
  literally (`a.b` is the key `a.b`, not `b` inside `a`). A Patch on an absent
  row, or on a row whose payload is not an object, does nothing.
- A Delete removes the row. A DeleteByFilter removes every row whose state at
  that op's seq matches the filter, so it applies to rows with seq below its
  own. A DeleteNamespace removes every row with a lower seq.

Format 2.0-draft behaviour: payloads are positional arrays. Adding a field to
any op changes its arity and breaks every existing decoder. The only safe
growth paths today are a new op-kind byte (refused by old readers) or a new
object version.

> **Required at 2.0** (7.5 item 5, "Named WAL ops"): op payloads as named
> maps, and a written rule for unknown op kinds and unknown flag bits.

Source: `v2/write/frame.rs:132-237,239-298,308-358`; `v2/types.rs:164-201`;
`server/mvs/shard-rs/Cargo.toml:55-56`; rmp-serde 1.3.1
`src/encode.rs:675-761`.

##### A.3.3.3 Flags and compression

| bit | name | meaning |
|---|---|---|
| 0 | ZSTD | the stored body is zstd; a reader decodes it with a streaming zstd decoder that accepts multiple and skippable frames |
| 1 | CALLS | the stored body opens with a call-records section in a zstd skippable frame; always written together with bit 0 |
| 2 to 15 | none | ignored by every reader |

Compression rule, as written:

- With no call records: the body is raw frames when its length is at most
  65,536 bytes, and zstd (level 1, one frame) when it is longer. The
  threshold is strict: a 65,536-byte body is stored raw.
- With call records: the body is always compressed, and bit 0 and bit 1 are
  both set.

A reader MUST NOT infer compression from the body length; it MUST read
bit 0.

Call-records layout (bit 1 set), at the start of the stored body:

| offset | size | type | meaning |
|---|---|---|---|
| 0 | 4 | u32 LE | `0x184D2A5C`, a zstd skippable-frame magic (RFC 8878 3.1.2) |
| 4 | 4 | u32 LE | section length `m` |
| 8 | 4 | u32 LE | CRC-32 (IEEE) of the next `m - 4` bytes |
| 12 | m - 4 | msgpack | `[[id: bin(16 bytes), outcomes: [[found: bool, applied: bool, error: str or nil], ...]], ...]` |
| 8 + m | rest | zstd | the op frames, compressed |

A version-1 reader that knows only bit 0 hands the whole stored body to the
zstd decoder, which skips the skippable frame, so it reads the same ops and
the same digests. A reader that wants a commit's call records reads only the
head of the object; the object xxh3 is then unchecked and the section CRC is
the integrity check.

Format 2.0-draft behaviour: unknown flag bits are ignored silently. Bit 1 was
added under version 1 by relying on zstd's skippable-frame rule.

> **Required at 2.0** (7.5 item 5 and evolution rule 2): a written policy for
> unknown flag bits, separating bits a reader may ignore from bits it must
> refuse.

Source: `v2/write/frame.rs:24-45,65-74,451-466,486-543,564-592,701-710`.

##### A.3.3.4 Op vocabulary and schema

The op vocabulary is closed at kinds 1 to 5. A reader MUST refuse any other
kind byte; the shard maps that refusal, and an unknown version, to
`UnknownTag` (gRPC `FAILED_PRECONDITION`). Kind 0 is never written and is
refused.

Format 2.0-draft behaviour: there is no schema op. A field's metric and
dimension do not appear in the log. The compactor takes the metric from its
own configuration (default cosine) and the dimension from the first vector it
sees.

> **Required at 2.0** (7.5 item 2): a create-field op or namespace config
> object; and (7.5 evolution rule 4) every enum, op kinds included, reserves 0
> for unknown as a declared rule.

Source: `v2/write/frame.rs:249-298,355-356,737-739`;
`v2/write/commit_log.rs:244-250`; `v2/types.rs:180-201,236-249`;
freeze audit section 1, "WAL commit object".

#### A.3.4 Chain entries

`P/chain/<desc(seq)>.json`, compact UTF-8 JSON, created with a create-only
put. Each entry is the commit point of one generation. `seq` is dense from 1.

| field | JSON type | meaning |
|---|---|---|
| seq | integer | this entry's number, equal to the number in its key |
| gen_id | string | the generation it commits |
| frontier | integer | that generation's frontier |
| prev | string or null | the base generation's id; null for seq 1 |
| meta | ObjRef | the generation's `meta.json`, with size and xxh3 |
| wal_setsum | string | A1 sum, equal to the meta's (section 5.2); empty only before A1 |
| wal_ops | integer | equal to the meta's |

Rules:

- `seq` MUST equal the number its key names.
- `prev` of entry `k` MUST be the `gen_id` of entry `k - 1`; entry 1 has
  `prev` null.
- `frontier` MUST NOT decrease along the chain. Equal frontiers are allowed:
  two generations can publish at one frontier, and the later chain entry is
  current.
- The generation id MUST carry the entry's frontier (section 2.4).
- The `meta.json` it names MUST match `meta` by size and xxh3, and MUST agree
  on `gen_id`, `frontier`, `prev` and `namespace`.
- `wal_setsum`/`wal_ops` MUST equal those in the named `meta.json`.

Format 2.0-draft behaviour: the entry has no version field. Unknown fields
are ignored. The serving reader checks only the meta digest and the meta's
own `format`; the seq-to-key check and the gen-id agreement are made by
`latest_meta` (the compactor's path) and by fsck.

> **Required at 2.0** (7.5 item 1): a version on the chain entry, and
> `required_features`/`optional_features` there as in `meta.json`.

Source: `v2/segment/meta.rs:339-368`; `v2/segment/writer.rs:741-786,
1149-1194`; `v2/segment/fsck.rs:86-161,741-748`;
`v2/read/resolve.rs:93-155`.

#### A.3.5 Namespace records

**exists.json.** `P/exists.json`, created once (create-or-get) by whatever
creates a namespace before its first commit or generation (namespace
creation, the converter's base). Body `{ "format": 1, "created_by": string }`.
Readers test presence only (a HEAD); the body is for operators. A read of a
namespace with no chain entry, no commit and no existence record MUST be
refused `NOT_FOUND`, never answered empty.

**branch.json.** `P/branch.json`, created first by a fork into an empty
namespace, create-only. JSON `BranchRecord`: `format` (MUST be 1, any other
value is refused), `source` (namespace id), `position`, `base` (generation id,
omitted when none), `base_frontier`, `copied`, `created_ms`, `at_ms`
(restore by time, optional), `remap` (the namespace remap), `entity_ids`
(optional map). Its presence makes the namespace a branch. A branch MUST NOT
be served until its WAL reaches `position`. A fork writes, in order:
`branch.json`; if the source has a generation at or below the fork point, a
copy of the members in that generation's own directory and a format-2
`meta.json` whose `blobs` (and any carried keyword directory under an older
generation's directory) name the source's keys, then chain entry 1 carrying the source
entry's `wal_setsum`/`wal_ops`; then the source's commits above the base
frontier up to `position`, under the same numbers, re-encoded with ids
remapped and with the original writer uid, nonce and created time; commit
`position` last.

**compactor.lease.** `P/compactor.lease/<epoch:020>.json`, create-only,
ascending. Body `{ "holder": string, "expires_at": RFC 3339 string,
"gen_base": string }` (empty `gen_base` when the namespace has no
generation). The newest epoch is read by listing the whole prefix and taking
the last parseable key. The lease is advisory; the chain's create-only entry
is the safety. Epochs two below a newly taken one are deleted, best effort.

**convert/.** Converter progress records, create-only. No serving reader
reads them. Their contents are converter state outside this format.

**pods/.** `pods/<uid:032x>.json`, where `<uid:032x>` is the 16-byte writer
uid read as a big-endian u128 in 32 lowercase hex digits. Body
`{ "pod_uid": string, "addr": string }`, written by an unconditional put when
a pod starts. Used to name the pod holding a fenced namespace. Never deleted
today.

Format 2.0-draft behaviour: the lease and pod records carry no version.

> **Required at 2.0** (7.5 extension point "Versions on the lease and
> pod-record JSON").

Source: `v2/keys.rs:31-52,102-113`; `v2/types.rs:386-402`;
`v2/convert/base.rs:344-351`; `v2/read/resolve.rs:76-91,240-270`;
`v2/fork/mod.rs:1-49,73-74,128-200,655-686,796-808`;
`v2/write/lease.rs:1-13,40-122`; `v2/write/mod.rs:60-67`;
`v2/route/pods.rs:1-48,83-88`.

### A.4 The commit protocol

#### A.4.1 What the store MUST provide

The v2 write path rests on two store behaviours and uses no compare-and-swap
on an existing object:

1. **Create-only PUT.** A put that writes only when the key is absent, with
   the store itself deciding (S3 `If-None-Match: *`, GCS JSON API
   `ifGenerationMatch=0`). A backend that cannot express the precondition
   MUST return an error and write nothing.
2. **Strongly consistent, byte-ordered LIST.** A LIST started after a put is
   acknowledged MUST include that key, and keys MUST come back in byte order.

Enforced at boot: every role that writes the v2 store refuses a GCS endpoint
reached through the S3 XML API (which ignores `If-None-Match`), then proves
create-only on a fresh key under `probe/create-only/`: a first create lands, a
second create of the same key is refused, and the key still holds the first
body. The probe key is deleted afterwards. The `fs` backend is refused for
create-only puts because its check races.

Puts are not retried inside the store adapter. A retried create-only put
whose first try landed answers "refused", and only the caller can tell that
from a foreign writer by reading the bytes back (section 4.2).

Source: `v2/write/store.rs:1-11,22-90,100-105,516-541,900-993`;
`v2/segment/store.rs:1-5,28-46,192-204`; `v2/serve.rs:1791`.

#### A.4.2 WAL writer

One committer per namespace per process. For each group of ops:

1. **Choose `n`.** If this writer committed `n - 1` itself, `n` is the next
   number. Otherwise LIST `P/wal/` with limit 1, parse the first key with
   `parse_wal_commit`, take the larger of that and the highest number this
   writer has seen, and add 1. If the LIST fails, nothing was stored and the
   group is answered `NotCommitted`.
2. **Encode** the group (section 3.3) with a fresh random nonce and the
   current time.
3. **Create-only PUT** at `P/wal/<desc(n)>.wal`.
   - Written: the group is committed at `n`; the writer owns `n + 1`.
   - Refused: the number is taken. Go to read-back; do not put again.
   - Error or timeout: the put may have landed. Go to read-back.
4. **Read back** `n`:
   - bytes equal to ours: committed at `n` (the response was lost);
   - other bytes: another writer owns `n`. The group is refused `Fenced`,
     naming the holder's writer uid when its header decodes. The writer
     forgets its next number and LISTs before its next group;
   - absent: retry the same bytes at the same `n` with capped backoff.
5. **Deadline.** If a refused put came before any put of ours could have
   landed, nothing of the group is at `n`: answer `NotCommitted`. Otherwise
   an unresolved group is answered `StoreTimeout` ("may have committed"), and
   the writer forgets its next number.

A writer MUST treat a refused create as proof only that the key is taken,
and MUST decide ownership by comparing stored bytes with its own. Because the
nonce is random per encode, two attempts of the same ops by different
writers never compare equal.

A conditional append (`append_at`) commits only at `at + 1`; any other next
number is refused `Fenced`.

Source: `v2/write/commit_log.rs:1-51,733-827,994-1200,1202-1255`.

#### A.4.3 WAL reader

To read the commits after position `a`:

1. LIST `P/wal/` stopping at the key of `a` (`desc(a)`): in A2 order every key
   that sorts before it names a newer commit.
2. Parse each name, keep numbers above `a`, sort ascending.
3. The numbers MUST be exactly `a + 1, a + 2, ...`. A gap is a missing
   object and MUST be refused (`BlockMissing`), never read as "nothing
   there".
4. GET each commit, decode it (section 3.3.1) and check that its header's
   commit number equals the key's.

The latest position is the first key of a LIST of limit 1, or 0 when
`P/wal/` is empty.

A reader may assume: a commit object never changes once it exists; commit
numbers are dense from 1 up to the newest; every acknowledged write is in a
commit visible to any LIST that starts after the acknowledgement.

Source: `v2/write/commit_log.rs:1649-1654,1688-1784`; `v2/keys.rs:59-73`.

#### A.4.4 Generation writer (compactor, converter, fork)

A generation is written members first and committed last:

1. Choose the base: the current generation (section 4.5), or none for the
   namespace's first. The new frontier MUST be at or above the base's.
2. Write every member with a create-only put: cluster objects, deltas,
   postings, runs, BM25 files under `blobs/`, then heads, fine rows and
   keyword directories under `gen/<gen_id>/`. A refused create of a member is
   a hard error: every v2 key is written once (I16).
3. Write `meta.json` create-only.
4. Stat every key this writer put and check its size.
5. Read the current chain entry. The new entry's `seq` is 1 when there is no
   chain and no base; `latest.seq + 1` when the latest entry's `gen_id` is the
   base. Any other state is refused `Fenced` (another generation committed on
   this base, or the writer's base is stale).
6. Create-only PUT the chain entry at `P/chain/<desc(seq)>.json`. Refused
   means another writer committed `seq` first: `Fenced`. This put is the
   commit point.

The compactor also checks I19 (section 5.2) before step 6 and refuses to
publish when the base's sum plus the ops it applied differs from the base's
sum plus the ops it read.

A generation killed before step 6 leaves orphan members that no chain entry
reaches. No v2 code deletes them today.

Source: `v2/segment/writer.rs:1-4,85-122,184-197,271-290,728-736,
1001-1200`; `v2/write/compactor.rs:1-30,90-103`;
`v2/write/segment_sink.rs:1490-1506`.

#### A.4.5 Generation reader: picking the current generation

1. LIST `P/chain/` and take the first page (the serving reader asks for 8
   keys; the `fs` backend lists whole).
2. Parse each key with `chain_seq` and take the largest `seq`. No parseable
   key means the namespace has no generation.
3. GET that entry and decode it.
4. GET the `meta.json` it names, check size and xxh3 against the entry, and
   decode it (section 3.1).
5. Read the WAL after the generation's frontier (section 4.3) for the tail.

A namespace with no generation is valid. Its whole state is `exists.json` and
the WAL, read from position 0 (section 4.3): commits `1, 2, ...` in order.
This is what a new namespace looks like until its first fold, and what a
writer without a compactor produces.

A reader MAY cache the resolved generation; the serving reader trusts it for
1 s (`CHAIN_TTL`). A reader whose tail read finds a gap above its frontier
MUST re-resolve the chain once, since a newer generation may have folded
those commits.

A chain entry or `meta.json` that does not decode is refused `UnknownTag`
(gRPC `FAILED_PRECONDITION`), which the router retries on another pod.

Source: `v2/read/resolve.rs:34-155,298-330`; `v2/read/mod.rs:101`;
`v2/segment/writer.rs:739-786`.

#### A.4.6 Conflict detection, summarised

| conflict | detected by | answer |
|---|---|---|
| two writers, one WAL number | create-only put, then byte compare on read-back | loser `Fenced` (not stored) or `NotCommitted` |
| two compactors, one base | chain entry `seq` create-only; base check before it | loser `Fenced` |
| a stale base | latest chain entry's `gen_id` differs from the base | `Fenced` |
| a member key reused | create-only member put refused | hard error (I16) |
| two forks into one namespace | `branch.json` create-only | second fork `Raced`/refused |
| a reader behind the writer | LIST is strongly consistent; a fenced read waits for its position | `PositionNotReached` at deadline |

Source: as sections 4.2 to 4.5; `v2/fork/mod.rs:9-13,677-686`;
`v2/read/resolve.rs:1-14`.

### A.5 Integrity

#### A.5.1 Digests and checksums in use

| algorithm | over | stored where | checked by |
|---|---|---|---|
| xxh3-64, seed 0 | a WAL commit object's header and stored body | the object's footer, u64 LE | every decode of a commit |
| CRC-32 IEEE (`crc32fast`) | one op frame's kind byte and payload | the frame header, u32 LE | every frame decode |
| CRC-32 IEEE | the call-records msgpack | the call-records section, u32 LE | reads of call records |
| SHA-256 | one op frame's kind byte and payload, as stored | not stored per op; folded into the setsum | setsum computation |
| setsum (8 lanes, section 5.2) | every op of the WAL up to a frontier | `wal_setsum` (64 hex) and `wal_ops` in `meta.json` and the chain entry | the compactor before publishing; fsck; `mvs v2-fsck` |
| xxh3-64, seed 0 | a whole object | `ObjRef.xxh3` (JSON integer): `meta` in the chain entry; `head`, `fine`, sidecars, runs and postings in `meta.json`; `[key, size, xxh3]` in `blobs` | readers before using the bytes; fsck |
| xxh3-64, seed 0 | a byte range | `BlockRef.xxh3` (footers, sections) | readers on every range read |
| xxh3-64 trailer | segment objects | inside each object | part 2 |
| xxh3-128 | a non-UUID pod instance name | writer uid, not an integrity check | n/a |

zstd frames are written without relying on zstd's own content checksum. The
object xxh3 covers the compressed bytes; the frame CRCs and the setsum cover
the decompressed op bytes.

Format 2.0-draft behaviour: no digest records an algorithm id. The algorithm
is implied by the field or object type.

> **Required at 2.0** (7.5 evolution rule 1): every object ends with a digest
> whose algorithm id is stored, and begins with a fixed layout of magic,
> format major and length. The WAL object has magic and version but no total
> length field and no digest algorithm id. `meta.json` and the chain entry
> have neither.

Source: `v2/write/frame.rs:52-54,443-447,479-481,486-509,652-671,731-742`;
`v2/setsum.rs:1-22,41-47`; `v2/segment/meta.rs:40-46,252-263,346-352`;
`v2/types.rs:154-162`; `v2/route/pods.rs:34-39`.

#### A.5.2 The running setsum (A1, invariant I19)

The construction is Chroma wal3's setsum:

```
d(op)    = SHA-256(kind byte || msgpack payload), over the frame as stored
lane_i   = u32 LE of d(op)[4i .. 4i+4] mod p_i,  for i in 0..8
sum_i    = (sum_i + lane_i) mod p_i
p        = [4294967291, 4294967279, 4294967231, 4294967197,
            4294967189, 4294967161, 4294967143, 4294967111]
```

The empty sum is all lanes zero. Addition is associative, commutative and
invertible, so a range's sum does not depend on how it was split into commits
or folds, and an op counted twice or dropped changes the sum. `wal_ops`
counts the ops summed.

Encoding: `wal_setsum` is 64 lowercase hex characters, the 8 lanes in order,
each lane as 4 bytes little-endian. A reader MUST refuse a lane whose value
is not below its prime. An empty string means the generation was written
before A1 and records no sum.

I19: for consecutive chain entries `prev` and `gen`,

```
gen.wal_sum = prev.wal_sum + sum(d(op) for every op of commits (prev.frontier, gen.frontier])
```

with the first entry's predecessor taken as the empty sum at frontier 0. When
two entries share a frontier, their sums MUST be equal. The digest is taken
from stored bytes, so no frame change was needed for A1.

A checker MUST count a step whose commits are no longer retained as
unmeasured, never as passing, and MUST report a hole in the WAL above its
oldest retained commit. A step whose recorded op count is below its base's is
a failure even when unmeasured.

A1 landed as `5826f05ff45` (authored 2026-10-23, committed to main
2026-10-25 15:52 -0400). The shard's fsck and `msf-read`'s `mvs v2-fsck`
compute I19 independently and are pinned together by
`server/mvs/shard-rs/tests/v2_setsum_msf_read.rs`.

Source: `v2/setsum.rs:1-181`; `v2/write/frame.rs:677-691`;
`v2/segment/fsck.rs:713-838`; `server/mvs/msf-read/src/v2.rs:1-103,
237-336`; `server/mvs/shard-rs/tests/v2_setsum_msf_read.rs:1-3`.

### A.6 Versioning

#### A.6.1 Technique tags

Each vector field carries a tag map (string keys to string values) that says
which technique wrote it. The authoritative copy is in the field's head
object (part 2). Every reader validates it when it decodes the head: a key
not in the registry, a value not in the key's list, a non-integer value for a
numeric key, or a mix of dense-only and multi-vector-only keys is refused
with `UnknownLayoutTag`, which the v2 reader maps to `UnknownTag`.

Registry as built (`rangeread/tags.rs` `KNOWN` and `NUMERIC`):

| key | accepted values |
|---|---|
| layout | `range_read` |
| layout_version | `1` |
| codes | `rabitq1`, `rabitq1pr` |
| rerank | `f16` |
| centroids | `q4`, `i8` |
| head | `one_level`, `two_level` |
| attr | `sq4` |
| candidates | `plaid`, `muvera` |
| tokens | `int8` |
| token_pooling | `off`, `2`, `3` |
| modality | `text`, `visual` |
| cluster_size, candidates_version, plaid_centroids, plaid_coarse, max_doc_tokens | any decimal u64 |

The multi-vector keys describe the range-read multi-vector layout, which no
v2 generation names; an `MVS_MVF1` field carries no tags (B.10.6). `muvera`
is registered and has no encoder, and the only multi-vector head reader
refuses it.

`meta.json` repeats the map as `FieldMeta.tags`. No v2 reader reads that copy;
it is written for people and tools. A reader MUST validate the head's tags.

Format 2.0-draft behaviour: refusal is the only policy. There is no class of
tags a reader may ignore.

> **Required at 2.0** (7.5 extension point "Split tags into required and
> ignorable classes, tied to a published registry"; evolution rule 4, every
> encoding, codec, quantizer and metric a registered id written in the file).

Source: `rangeread/tags.rs:1-13,18-88,190-222`; `rangeread/format.rs:523`;
`v2/segment/reader.rs:71-87`; `v2/segment/writer.rs:1026-1035`.

#### A.6.2 Readers first, as implemented

The rule in the design (section 7.8): a reader that understands version N+1
ships to every pod before any writer emits it. An older reader that meets a
newer object refuses it with `UnknownTag`, mapped to gRPC
`FAILED_PRECONDITION`, which the router retries on another pod. Every other
refusal maps to retryable `UNAVAILABLE`.

Where the refusal holds today:

| object | refused when | maps to |
|---|---|---|
| WAL commit | version ≠ 1, op kind ∉ 1..5 | `UnknownTag` |
| WAL commit | bad magic, digest, CRC, framing | `DigestMismatch` |
| meta.json | `format` ∉ {1, 2, 3, 4}, or `format` disagrees with `ancestors` and `multi`, or does not parse | `UnknownTag` (serving path) |
| chain entry | does not parse | `UnknownTag` (serving path) |
| branch.json | `format` ≠ 1 | fork error `Corrupt` |
| head tags | unknown key or value | `UnknownTag` |

Where it does not hold: unknown JSON fields in `meta.json`, the chain entry,
`exists.json`, `branch.json`, the lease and the pod record are ignored;
unknown WAL flag bits are ignored. A newer writer that adds meaning in either
place is read by an older reader as if the addition were absent. Part 2
covers the segment objects whose version is checked only by fsck.

`format` 2 of `meta.json` was the first readers-first gate: a build that
predates branches refuses a branch generation instead of serving or
collecting it. Formats 3 and 4 are the second: a build that predates
multi-vector fields refuses a generation that has one.

> **Required at 2.0** (7.5 evolution rules 2, 3, 5 and 9): feature checks
> before decoding; append-only features with frozen defaults; writer editions
> that refuse to emit outside the declared set; a conformance file using a
> fake future feature that every reader refuses, with a mechanical
> compatibility check in CI.

Source: `v2/types.rs:14-18,203-249`; `v2/write/commit_log.rs:237-250`;
`v2/read/resolve.rs:139-153`; `v2/segment/meta.rs:18-22,302-317`;
`v2/fork/mod.rs:192-198`;
Mixpeek's object-storage design (internal) 7.8.

### A.7 Invariants (the validator's rule set)

`segment::fsck` (in the shard) is the closest reference reader for a whole
prefix. `msf-read`'s `mvs v2-fsck` independently checks I19 and the WAL. For
one namespace:

- **Chain.** Keys parse and run dense from seq 1; each entry's `seq` matches
  its key; `prev` names the previous entry's generation; frontiers never
  decrease; each `gen_id` carries its frontier; each `meta.json` matches its
  entry by size and digest and agrees on `gen_id`, `frontier`, `prev` and
  `namespace`.
- **BM25 analyzers.** Each `bm25[F]` record's `analyzer` is absent or a known
  name, never `"default"` and never padded, so each state has one encoding;
  the field's tantivy schema is the one that analyzer builds (B.8).
- **Declared text fields.** When `bm25_declared` is present, at least one value
  is a reason, a field mapped to `null` is in `bm25`, and a field mapped to a
  reason is not.
- **I16.** A key under `blobs/` names one (size, xxh3) in every generation
  that lists it; each generation's `blobs` is sorted and unique; every listed
  key is under the namespace's `blobs/` or a listed ancestor's; no generation
  lists a blob whose embedded generation id has a frontier above its own.
- **Current generation's members.** Every listed blob exists with its size
  and digest; every object a head, run or postings record names is listed
  (part 2 details the per-object checks).
- **I17, I18.** Part 2 (id resolution and run order).
- **I19.** Section 5.2, including WAL holes above the oldest retained commit
  and each commit's header number matching its key.

Source: `v2/segment/fsck.rs:1-23,71-214,216-247,713-838`;
`server/mvs/msf-read/src/v2.rs:1-23,237-336`.

### A.8 Gaps against 7.5, in one table

| 7.5 item | state at `e5b01f58ff4` |
|---|---|
| 1 Feature gating in meta.json and chain entry; chain entry version | absent |
| 2 Schema in durable data | absent; metric from compactor config |
| 3 A1 running setsum; A2 newest-first keys | both landed (`5826f05ff45`, `872e75fe203`) |
| 4 Relative blob keys; escaped namespace id | keys absolute; id restricted to `[A-Za-z0-9_-]{1,128}`, not escaped |
| 5 Named WAL ops; rule for unknown flag bits and kinds | positional; unknown kinds refused, unknown flags ignored, no written rule |
| Root `FORMAT` marker | absent |
| Versions on lease and pod record | absent |
| Encryption slot | absent |
| Digest algorithm id stored | absent |

Items 6 and 7 of 7.5 and the remaining extension points concern segment and
index objects and are part 2's.

Source: sections above; Mixpeek's format plan, section 7.5 (internal).

### A.9 Open questions

Things a second implementer would have to guess from the code as it stands.

1. **msgpack dialect.** WAL payloads are whatever rmp-serde 1.3.1 emits:
   structs as arrays, enum variants as one-entry maps keyed by the Rust
   variant name (`"Dense"`, `"Sparse"`, `"Multi"`), integers in their
   smallest encoding. Must a second writer match those choices, and must a
   reader accept other integer widths, `str` where `bin` is expected, or a
   variant index instead of a name? No published test vector pins the bytes.
2. **Kind 5 payload.** The writer emits an empty payload for DeleteNamespace;
   the decoder ignores any payload bytes. Is a non-empty kind-5 payload valid?
3. **Bit 1 without bit 0.** The writer always sets both. A reader seeing bit
   1 alone would parse call records from the head and then treat the whole
   stored body, skippable frame included, as raw frames and fail. Is that
   combination invalid, and must a reader say so?
4. **Compression threshold.** Is "zstd above 64 KiB" a writer obligation or
   a hint? Readers accept compressed and raw bodies of any size; zstd level
   and frame count are unspecified.
5. **Commit number ceiling.** `seq = n << 24 | i` overflows u64 for
   `n ≥ 2^40`. No code checks `n`. What should a writer do there?
6. **`created` time.** Restore by time resolves an instant from commit
   headers' `created` (writer clocks). Monotonicity across writers is not
   guaranteed. What may a reader assume?
7. **Chain pruning versus density.** fsck and `mvs v2-fsck` require chain
   entries dense from seq 1. The design's planned janitor (S4c) prunes chain
   entries older than the oldest kept generation. Which rule governs a pruned
   chain?
8. **Which chain checks are required.** The serving reader takes the largest
   parseable seq from the first 8 keys and checks only the meta digest. The
   compactor's `latest_meta` also checks seq against the key and gen-id
   agreement; fsck checks everything. Which checks must a conforming reader
   make? And why a page of 8: what stray keys under `chain/` is that meant to
   tolerate?
9. **meta.json `tags`.** The v2 copy is written and never read. The
   `rangeread/tags.rs` doc names the mirror `field_tags` (the v1 range-read
   writer's key); v2 names it `tags`. If the meta copy and the head disagree,
   which is authoritative? This spec says the head.
10. **u64 digests as JSON numbers.** `xxh3` values in `ObjRef`, `BlockRef`
    and `blobs` are JSON integers up to 2^64 - 1. JSON readers that parse
    numbers as IEEE doubles lose them. Should they be hex strings?
11. **JSON byte form.** `meta.json` is pretty-printed and the chain entry is
    compact. Field order follows Rust declaration order and maps are sorted
    by key bytes. Nothing needs to reproduce the bytes today, but the
    `blobs` order rule ("sorted by key") is by Rust `String` ordering, which
    is byte order of UTF-8. Is that the normative order?
12. **The serving reader's `meta.json` checks.** The serving path does not
    compare `meta.namespace` with the namespace it is reading, which fsck
    does. Format 2 lets a generation name other prefixes on purpose. Must a
    reader check `namespace`, and refuse a blob key outside its namespace and
    listed ancestors on the query path?
13. **Branch setsums.** A branch's chain entry 1 carries the source's
    cumulative `wal_setsum`, computed over source ops, while the branch's WAL
    holds remapped ops with different digests. I19 stays consistent step to
    step, but the branch's "running sum" mixes two id spaces. What does a
    branch's `wal_setsum` mean, and can a checker compare a branch to its
    source?
14. **Generation id case.** The writer emits lowercase hex for the uid;
    `gen_frontier` accepts uppercase too. Is `g-...-DEADBEEF` a valid id?
15. **Generation uid collisions.** The 32-bit generation uid is random per
    fold unless configured. Two folds at one frontier with the same uid
    collide on every member key and fail on I16. Is that the intended
    handling, or should the id carry more entropy?
16. **Commit objects carry no namespace.** A commit copied between prefixes
    decodes identically (the fork relies on this). Should a 2.0 header bind
    the commit to its namespace?
17. **Lease naming.** The lease chain keeps ascending names, is read by a
    full LIST, and deletes old epochs (the only delete in the v2 protocol
    besides the boot probe). Is it part of the format at all, given it is
    advisory?
18. **Stale header comment.** `frame.rs:1` still names the commit key
    `P/wal/<commit:020>.wal` (ascending). `msf-read` says it was written from
    that comment, and it reads the commit number from the header, so it is
    unaffected. The key rule in this spec is section 2.4.
19. **Segment store and `fs`.** The WAL store refuses `fs` explicitly; the
    segment store (`OpStore::new`) refuses only backends that do not declare
    a create-only write. Is a generation written to `fs` valid?
20. **GCS status.** The freeze audit records serving on S3-dialect stores
    only; `origin/main` now has a GCS JSON-API target and a boot probe for
    it. Which stores are conforming is a deployment fact this spec cannot
    settle from code; it states only the two required behaviours (section
    4.1).

## Part B. Segment and index objects

### B.1 Conventions

#### B.1.1 Encoding

- All integers and floats are little-endian. `u8`, `u16`, `u32`, `u64` are
  unsigned. `f16`, `f32`, `f64` are IEEE 754 binary16, binary32, binary64.
- `str16` is a `u16` byte length followed by that many bytes of UTF-8. A
  reader MUST refuse invalid UTF-8 (every decoder calls `String::from_utf8` or
  `str::from_utf8`). No terminator, no padding.
- String order, wherever this document says "sorted", is byte order of the
  UTF-8 encoding (Rust `str` ordering).
- Magics are 8 ASCII bytes. The trailing digit is part of the name; there is
  no separate major-version byte unless a layout table shows a `version`
  field.

Source: `rangeread/format.rs:1-2,339-375`; `v2/segment/runs.rs:353-382`;
`v2/segment/postings.rs:426-438`.

#### B.1.2 Digests

Every digest in this part is xxh3-64 with seed 0 (`xxhash-rust` 0.8,
`xxh3_64`), stored as `u64`. Two references carry digests from the
generation into these objects:

- `ObjRef {key, size, xxh3}`: a whole object. The xxh3 covers every byte.
- `BlockRef {key, off, len, xxh3}`: a byte range. The xxh3 covers exactly
  `len` bytes at `off`.

A reader fetching through an `ObjRef` or `BlockRef` MUST compare the digest
before decoding (the fetcher refuses with `DigestMismatch` otherwise). Some
ranges are fetched with a length check only; section 9 lists them.

Source: `v2/segment/meta.rs:42-46`; `v2/types.rs:154-162`;
`v2/segment/reader.rs:123-167`; `server/mvs/shard-rs/Cargo.toml:63`.

#### B.1.3 Object inventory

| Magic | Object | Version field | Version checked on the query path | Listed by the generation through |
|---|---|---|---|---|
| `MVS_RRH1` | dense field head | `u32`, 2 to 5 | yes, refused outside 2..5 | `fields[F].head` |
| (none) | `fine.bin`, fine rows of a v5 head | none | n/a | `fields[F].fine` |
| `MVS_RRC2` / `MVS_RRF2` | cluster object (head / trailer magic) | none (flags word) | no | `head.objects[*]` |
| `MVS_RRX1` | delta sidecar (tombstones) | `u32`, 1 | yes | `fields[F].deltas[base][*].sidecar` |
| `MVS_PST2` | payload run | `u32`, 1 | no (fsck only) | `payload_runs[*]` |
| `MVS_IDX1` | id-index run | `u32`, 1 | no (fsck only) | `id_runs[*]` |
| `MVS_RRD1` | keyword directory | none | n/a | `postings[P].parts[F].dir` |
| `MVS_RRK1` | keyword row sets | `u32`, 1 | no | `postings[P].parts[F].body` |
| `MVS_RRN1` | numeric column | `u32`, 1 | no | `postings[P].parts[F].body`, `.footer` |
| `MVS_RRS1` | sorted string column | `u32`, 1 | no | `postings[P].parts[F].body`, `.footer` |
| (none) | BM25 tantivy files | none | n/a | `bm25[F].files[*]` |
| `MVS_MVF1` | multi-vector field | `u32`, 1 | no (fold and get-by-id only) | `multi[F].obj`, `.dir`, `.tok8`, `.tok32` |

`P` is a payload path or a reserved part name (section 7.1), `F` a vector
field name. The `meta.json` fields named in the last column are part 1's;
this part uses them only to say where a reader finds each object.

Source: `v2/segment/mod.rs:1-24`; `rangeread/format.rs:7-15,988`;
`v2/segment/runs.rs:39-41`; `v2/segment/postings.rs:58-59,371-372,593-594`;
`v2/segment/delta.rs:37-38`; `v2/segment/meta.rs:49-72,89-98,108-122,146-168,226-231`.

> **Required at 2.0** (7.5 extension point "check object versions on the
> query path"): `MVS_PST2`, `MVS_IDX1`, `MVS_RRK1`, `MVS_RRN1`, `MVS_RRS1`
> and `MVS_RRC2` are decoded on the query path from ranges named elsewhere,
> so their headers are never read and a future version would be decoded as
> version 1. `MVS_RRD1` has no version field at all.

#### B.1.4 Trailer shapes

Three trailer shapes occur. None stores a digest algorithm id.

| Shape | Bytes, in order | Used by |
|---|---|---|
| A | `u64 xxh3(all preceding bytes)` | `MVS_RRH1`, `MVS_RRD1` |
| B | `u64 xxh3(all preceding bytes)` then the 8-byte magic again | `MVS_RRX1` |
| C | `u32 footer_len`, `u64 xxh3(all preceding bytes)`, 8-byte trailer magic | `MVS_RRC2` (trailer magic `MVS_RRF2`), `MVS_PST2`, `MVS_IDX1`, `MVS_RRK1`, `MVS_RRN1`, `MVS_RRS1` (trailer magic equals the head magic) |

In shape C, `footer_len` counts the footer bytes before the `u32` itself,
except in `MVS_RRC2`, where it counts from the footer start to the end of the
object including the `u32`, the digest and the magic (section 3.3).

> **Required at 2.0** (7.5 evolution rule 1): every object begins with a
> fixed layout (magic, format major, length) and ends with a digest whose
> algorithm id is stored. Today the algorithm is implied by the magic.

### B.2 Dense field head, `MVS_RRH1`

One head per dense vector field per generation. The writer emits version 4
(one level) when the field has at most 16,384 clusters, else version 5 (two
levels) plus a `fine.bin`. Readers MUST accept versions 2 to 5 and MUST
refuse any other version before parsing further.

Source: `rangeread/format.rs:9-15,476-494`; `v2/segment/head.rs:22-23,72-80`;
`v2/segment/writer.rs:1026-1043`.

#### B.2.1 Fixed header

| Offset | Size | Type | Field | Notes |
|---|---|---|---|---|
| 0 | 8 | bytes | magic | `MVS_RRH1` |
| 8 | 4 | u32 | version | 2, 3, 4 or 5 |
| 12 | 4 | u32 | dim | dimension of every vector in the field |
| 16 | 4 | u32 | metric | enum, section 2.8 |
| 20 | 4 | u32 | n_clusters | sub-clusters in the field |
| 24 | 4 | u32 | n_objects | cluster objects named |
| 28 | 4 | u32 | default_nprobe | writer writes 24 |
| 32 | 8 | u64 | frontier | WAL position the field covers (the generation's frontier) |
| 40 | 4 | u32 | centroid_bits | present from version 3; 8 or 4; version 2 implies 8 |

A reader MUST refuse a head shorter than 48 bytes and MUST refuse
`centroid_bits` other than 8 or 4. A version 5 head MUST carry
`centroid_bits = 8`.

Source: `rangeread/format.rs:421-432,476-506,553-554`; `rangeread/mod.rs:83`.

#### B.2.2 Tag table (versions 4 and 5)

Immediately after the fixed header:

```
u16 n_tags
n_tags x ( str16 key, str16 value )
```

The writer emits keys in sorted order with no duplicates. The reader inserts
into a map, so a duplicate key keeps its last value, and does not require
order. A version 2 or 3 head has no tag table; the reader substitutes
defaults: version 2 reads as `cluster_size=1000, centroids=i8`, version 3 as
`cluster_size=400, centroids=q4`, both with `layout=range_read,
layout_version=1, codes=rabitq1, rerank=f16, attr=sq4`.

Registry as this build reads it. A reader MUST refuse a key outside the
registry, a value outside its key's list, a non-decimal value for a numeric
key, and a field carrying both a dense-only key and a multi-vector-only key
(error `UnknownLayoutTag`, gRPC `FAILED_PRECONDITION` as `UnknownTag`).

| Key | Accepted values | Class |
|---|---|---|
| `layout` | `range_read` | |
| `layout_version` | `1` | |
| `codes` | `rabitq1`, `rabitq1pr`, `rq4` | dense only, shaping |
| `rerank` | `f16` | dense only, shaping |
| `centroids` | `q4`, `i8` | shaping |
| `head` | `one_level`, `two_level` | dense only |
| `attr` | `sq4` | dense only, shaping |
| `candidates` | `plaid`, `muvera` | multi-vector only, shaping |
| `tokens` | `int8` | multi-vector only, shaping |
| `token_pooling` | `off`, `2`, `3` | multi-vector only, shaping |
| `modality` | `text`, `visual` | multi-vector only |
| `cluster_size` | any decimal u64 | shaping |
| `candidates_version`, `plaid_centroids`, `plaid_coarse` | any decimal u64 | multi-vector only, shaping |
| `max_doc_tokens` | any decimal u64 | multi-vector only |

A v2 generation writes, for every dense field:
`layout=range_read, layout_version=1, codes=rabitq1, rerank=f16,
centroids=i8, cluster_size=400, attr=sq4`, and for a two-level head also
`head=two_level` (the encoder sets `centroids=i8` and `head=two_level` in the
head bytes itself). `codes=rabitq1pr` is readable but no writer on this
commit emits it (`rangeread::CODES` is `Padded`).

Consistency checks a reader MUST apply: if `head` is present it equals
`two_level` exactly when the version is 5 and `one_level` otherwise; if
`centroids` is present it equals `i8` when `centroid_bits` is 8 and `q4` when
4. An absent `codes` tag means `rabitq1`.

The same map is mirrored in `meta.json` as the field's `tags` (part 1).

Source: `rangeread/tags.rs:20-86,125-150,182-223`;
`rangeread/format.rs:226-236,433-438,507-535`; `rangeread/mod.rs:44-62`;
`rangeread/build.rs:165-171`; `v2/segment/reader.rs:71-86`.

> **Required at 2.0** (7.5 extension point "split tags into required and
> ignorable classes, tied to a published registry"): every tag is required
> today; there is no ignorable class, so any new tag value breaks every older
> reader.

#### B.2.3 Object table

`n_objects` entries:

| Size | Type | Field |
|---|---|---|
| 2+n | str16 | key: the cluster object's key |
| 2+n | str16 | src_key: in v2, `pid/<decimal partition id>` |
| 8 | u64 | size of the object |
| 8 | u64 | xxh3 of the whole object |

In a v2 head every `src_key` is `pid/<pid>` and names the partition id of the
object (base partitions and delta objects alike). A reader resolves `key` as
a store-relative key when it starts with `ns/`, else relative to the
namespace prefix. v2 writers write store-relative keys.

Source: `rangeread/format.rs:439-446,536-552`; `v2/segment/head.rs:28-36,38-70`;
`v2/read/dense.rs:190-197`.

> **Required at 2.0** (7.5 item 4, relative blob keys): keys inside the head
> are absolute and include the namespace id, so a fork or rename rewrites the
> head and changes its digest.

#### B.2.4 Version 2 to 4 body

After the object table:

1. `n_clusters` cluster entries of 64 bytes each (`ClusterRef`, below), in
   head order. A reader MUST refuse an entry whose `object` is not below
   `n_objects`.
2. `n_clusters` centroids, in the same order. Each is an `f32 scale`
   followed by `dim` signed bytes (`centroid_bits = 8`) or `ceil(dim/2)`
   bytes of nibbles (`centroid_bits = 4`). Decoding: section 2.7.
3. The shape-A trailer. A reader MUST refuse trailing bytes between the last
   centroid and the trailer.

`ClusterRef`, 64 bytes:

| Offset | Size | Type | Field | Meaning |
|---|---|---|---|---|
| 0 | 4 | u32 | object | index into the object table (0 inside a cluster object's own footer) |
| 4 | 8 | u64 | code_off | code section offset in the object |
| 12 | 4 | u32 | code_len | code section length |
| 16 | 8 | u64 | ids_off | ids section offset |
| 24 | 4 | u32 | ids_len | ids section length |
| 28 | 8 | u64 | sq_off | SQ4 section offset |
| 36 | 4 | u32 | sq_len | SQ4 section length |
| 40 | 8 | u64 | rerank_off | first rerank row |
| 48 | 4 | u32 | row_bytes | rerank row stride |
| 52 | 4 | u32 | n | rows in the sub-cluster |
| 56 | 8 | u64 | code_xxh3 | xxh3 of the code section bytes |

Head order: the writer lists objects in ascending partition id and each
object's clusters contiguously, in the order of the object's own footer. A
cluster's position in this list is its **head ordinal**, the address space of
every postings object (section 7). A reader MUST treat the head ordinal as
the index in this list.

Source: `rangeread/format.rs:27-89,447-458,603-634`; `v2/segment/writer.rs:39-55`;
`v2/segment/head.rs:38-70`.

#### B.2.5 Version 5 body and `fine.bin`

After the object table:

```
str16 fine_key          key of the fine rows object
u32   row_bytes         MUST equal 64 + 4 + dim + 8
n_objects x group:
  u32 first             first head ordinal of the group
  u32 n                 clusters in the group
  u64 rows              rows under the group
  u64 code_bytes        sum of code_len under the group
  f32 scale             coarse centroid, int8 (section 2.7)
  dim x i8
shape-A trailer
```

Group `g` is object `g`. A reader MUST refuse groups whose `first` values do
not form one contiguous run from 0 (`first[g] == first[g-1] + n[g-1]`), MUST
refuse when the run does not end at `n_clusters`, and MUST refuse trailing
bytes. The head lists no cluster entries or fine centroids itself.

The writer sets the coarse centroid to the mean of the group's cluster
centroids (unquantised f32), divided by its L2 norm when the norm is above 0,
then int8-encoded.

`fine.bin` is `n_clusters` rows of `row_bytes` bytes, row `c` at offset
`c * row_bytes`, with no header or trailer:

| Size | Type | Field |
|---|---|---|
| 64 | ClusterRef | the cluster's entry; `object` MUST equal its group index |
| 4 | f32 | centroid scale |
| dim | i8 | centroid |
| 8 | u64 | xxh3 of the preceding 68 + dim bytes of the row |

A reader reads a group's rows as one range (`first * row_bytes`, length
`n * row_bytes`), MUST check every row's digest and MUST refuse a row whose
`object` differs from the group (a `fine.bin` paired with the wrong head).

Source: `rangeread/format.rs:124-146,169-260,286-330,553-584`;
`v2/segment/reader.rs:457-492`; `v2/read/dense.rs:328-417`.

#### B.2.6 Head digest and fetch

The last 8 bytes are xxh3 of everything before them. A reader MUST check it
before parsing. The generation's `ObjRef` also carries the whole-object
digest; a reader fetches a head above 1 MiB as parallel 1 MiB ranges and
checks the concatenation against that digest.

Source: `rangeread/format.rs:459-462,476-489`; `v2/segment/head.rs:25-26,86-97`;
`v2/read/dense.rs:257-295`.

#### B.2.7 Centroid encodings

Let `c` be a centroid of `dim` f32 components and `s = max_i |c_i|`
(f32, folded from 0.0).

int8 (`centroids=i8`, also coarse centroids and fine rows):

- Encode: `q_i = clamp(round(c_i / s * 127), -127, 127)` as i8, with `round`
  rounding half away from zero (Rust `f32::round`); all `q_i = 0` when
  `s = 0`. Store `s` as f32, then `q` as bytes.
- Decode: `c'_i = (q_i as f32) * s / 127.0`, evaluated in f32 left to right
  (multiply, then divide).

4-bit (`centroids=q4`, versions 3 and 4 only):

- Encode: `L_i = clamp(round(c_i / s * 7.5 + 7.5), 0, 15)`, all `L_i = 8`
  when `s = 0`. Pack two per byte, component `2k` in the low nibble and
  `2k+1` in the high nibble; an odd `dim` leaves the last high nibble 0.
- Decode: `c'_i = (L_i as f32 - 7.5) * (s / 7.5)`.

`rabitq1pr` codes are encoded against the int8-decoded centroid, so for that
code kind a reader MUST reproduce the int8 decode bit for bit (section 4.5),
and the reader refuses `rabitq1pr` on a head with 4-bit centroids.

Source: `rangeread/format.rs:376-419,612-631`; `rangeread/build.rs:214-219`;
`v2/read/dense.rs:788-813`.

> **Required at 2.0** (7.5 item 6): the decode formulas are published here
> but are still not described in the files; the `centroids` tag names only
> `q4` or `i8`.

#### B.2.8 Metric enum

| Code | Metric | Probe score for a centroid | Final score |
|---|---|---|---|
| 0 | cosine | `<q, c'>` | `<q, v> / (||q|| ||v||)`, 0 when either norm is 0 |
| 1 | L2 | `-||q - c'||^2` | `-||q - v||^2` |
| 2 | inner product | `<q, c'>` | `<q, v>` |

Format 2.0-draft behaviour: the head's metric is never validated. Every
reader path treats any code other than 0 and 2 as L2. The compactor takes a
new field's metric from process configuration, defaulting to cosine, and
`rangeread::metric_code` maps an unknown metric name to cosine.

Source: `rangeread/format.rs:22-25`; `rangeread/mod.rs:144-151`;
`rangeread/reader.rs:571-593`; `v2/read/dense.rs:164-176,348-355`;
`index/simd.rs:365-371`; `v2/write/segment_sink.rs:84-86,125`.

> **Required at 2.0** (7.5 item 2, schema in durable data; and rule 4,
> "every enum reserves 0 for unknown"): metric 0 is cosine today, so no code
> means unknown, and the metric is not in the WAL.

### B.3 Cluster object, `MVS_RRC2`

One object per placed partition (base or delta) of one dense field. The
generation lists it in the head's object table with size and digest.

#### B.3.1 Header, 24 bytes

| Offset | Size | Type | Field |
|---|---|---|---|
| 0 | 8 | bytes | `MVS_RRC2` |
| 8 | 4 | u32 | pid, the partition id |
| 12 | 4 | u32 | dim |
| 16 | 4 | u32 | n_sub, sub-clusters in the object |
| 20 | 4 | u32 | flags |

Flags: bit 0 `FLAG_F16_RERANK` (1), bit 1 `FLAG_RABITQ` (2). Writers write 3.
No reader reads the flags, `pid` or `dim`; only fsck reads `n_sub`.

Source: `rangeread/format.rs:17-20,808-814,862-882`.

#### B.3.2 Sections

After the header come four groups of sections, each group holding one
section per sub-cluster in sub-cluster order: every code section, then every
ids section, then every SQ4 section, then every rerank section. Within a
sub-cluster, row `r` is the same row in all four sections.

- **Code section**: section 4.
- **Ids section**: `n + 1` u32 offsets (the first is 0, each the running sum
  of id byte lengths), then the concatenated UTF-8 ids. Only fsck and the
  writer read it.
- **SQ4 section**: `n` rows of `8 + ceil(dim/2)` bytes: `f32 scale`
  (`max |x_i|`), `f32 norm` (`||x||`), then 4-bit levels packed as in 2.7
  (`L_i = clamp(round(x_i / scale * 7.5 + 7.5), 0, 15)`, 8 when scale is 0).
  Written; never read by a v2 query.
- **Rerank section**: `n` rows of `row_bytes = 2*dim + 2 + max_id` bytes,
  where `max_id` is the longest id in the sub-cluster:

| Size | Type | Field |
|---|---|---|
| 2*dim | f16[dim] | the vector, `half::f16::from_f32` (round to nearest even) |
| 2 | u16 | id length |
| id length | bytes | the id, UTF-8 |
| max_id - id length | bytes | zero padding |

A reader decoding a rerank row MUST refuse a row shorter than `2*dim + 2` and
an id running past the row. It does not check the padding.

Source: `rangeread/format.rs:686-746,748-773,795-850`; `rangeread/build.rs:186-251`.

#### B.3.3 Footer and trailer

```
n_sub x ClusterRef     64 bytes each, object = 0, offsets absolute in this object
u32 n_sub
u32 footer_len         = 64*n_sub + 4 + 4 + 8 + 8 (footer start to end of object)
u64 xxh3               of every byte before it
8 bytes                MVS_RRF2
```

The head copies these entries (with `object` set) and a query uses only the
head's copies. fsck checks the magics, the trailer digest, each code
section's digest and that the footer count equals the header's.

Source: `rangeread/format.rs:845-860,862-905`.

#### B.3.4 Limits

| Limit | Value | Enforced by |
|---|---|---|
| id length | at most 65,535 bytes | writer refuses |
| sub-clusters per object | at most 65,535 (`RowAddr.sub` is u16) | writer refuses |
| components | finite f32 | writer refuses non-finite input |
| rows per object | none in the format; the compactor builds near 2,048 and splits above 8,192 | writer policy |
| rows per sub-cluster | target 400 (`cluster_size`), by k-means | writer policy |
| `dim` | at least 1 | writer refuses 0 |

Format 2.0-draft behaviour: an f32 component above the f16 range becomes an
infinite f16 in the rerank row; the writer checks finiteness only on the f32
input.

Source: `v2/segment/cluster.rs:70-106`; `rangeread/build.rs:15-17`;
`v2/write/segment_sink.rs:117-124`.

> **Required at 2.0** (7.5 extension point "a `wide` flag reserved for
> every u16 limit that could bind"): ids and sub-clusters are capped at
> 65,535 with no flag reserved.

### B.4 RaBitQ codes and the quantizer

The `codes` tag selects the code section layout and the rotation. Neither the
rotation, its seed nor its algorithm is stored in any file.

> **Required at 2.0** (7.5 item 6, "a quantizer described in the files"):
> record the rotation algorithm id, seed and rounds as tags, move `rabitq1`
> off the library RNG, and keep the formulas below in the spec.

#### B.4.1 `rabitq1` code section

Let `P = max(8, next_power_of_two(dim))` and `bpv = P / 8`.

```
u32 n
n x bpv bytes      sign codes, row-major
n x f32            ||x||^2 of each original row (f32, summed in index order)
```

Bit `i` of a row's code is bit `i mod 8` (LSB first) of byte `i / 8`. The
decoder requires `4 + n * (bpv + 4) <= section length`, so trailing bytes are
tolerated. `ClusterRef.code_len` is the exact section length written.

Source: `rangeread/format.rs:648-685`; `index/rabitq.rs:53-56,104-147`;
`v2/read/dense.rs:809-813`.

#### B.4.2 `rabitq1` rotation

The rotation is `R = D_post * H * D_pre` on vectors zero-padded to `P`:

1. `u_i = v_i * a_i` for `i < dim`, `u_i = 0` for `dim <= i < P`.
2. In-place unnormalised Walsh-Hadamard transform of `u`: for
   `h = 1, 2, 4, ... < P`, for `i` in steps of `2h`, for `j` in
   `i .. i+h`: `(u_j, u_{j+h}) = (u_j + u_{j+h}, u_j - u_{j+h})`.
3. `(Rv)_i = u_i * ((1 / sqrt(P)) * b_i)`, f32.

`a` (pre signs) and `b` (post signs) are `P` values each in `{+1, -1}`, drawn
from one random stream: `a_0 .. a_{P-1}` first, then `b_0 .. b_{P-1}`. The
stream is `rand 0.8.5`'s `gen_bool(0.5)` over `rand_chacha 0.3.1`'s
`ChaCha8Rng::seed_from_u64(0x5241_4249_5451_0001)` with `rand_core 0.6.4`.
As those crates implement it (from their published source; this repository
holds no test vector for it):

- **Seed expansion** (`seed_from_u64`, PCG32): `state = 0x5241424954510001`;
  eight times: `state = state * 6364136223846793005 + 11634580027462260723`
  (mod 2^64); `x = rotr32(u32(((state >> 18) ^ state) >> 27), state >> 59)`;
  append `x` as 4 little-endian bytes. The 32 bytes are the ChaCha key.
- **Keystream**: ChaCha with 8 rounds (4 double rounds), constants
  `expand 32-byte k`, the key as words 4 to 11, a 64-bit block counter
  starting at 0 in words 12 (low) and 13 (high), words 14 and 15 zero. Each
  block outputs 16 words (state after rounds plus input state); blocks follow
  in counter order and words in index order.
- **Draws**: draw `k` is the u64 `w[2k] | (w[2k+1] << 32)` over the keystream
  words `w`. `gen_bool(0.5)` returns true when the draw is below `2^63`, that
  is, when bit 31 of `w[2k+1]` is 0. True maps to `+1`, false to `-1`.

The post signs therefore depend on `P`: for `P = 1024`, `b` is draws 1024 to
2047.

Source: `index/rabitq.rs:19-21,50-102,596-612`; `server/mvs/shard-rs/Cargo.toml:97-98`;
`server/mvs/shard-rs/Cargo.lock` (`rand` 0.8.5, `rand_chacha` 0.3.1,
`rand_core` 0.6.4).

#### B.4.3 `rabitq1pr` codes and rotation

Defined for `dim` a positive multiple of 64 only; the reader refuses it
otherwise, and refuses it on a head whose centroids are 4-bit. `bpv = dim / 8`.

Code section, whose length MUST be exactly `4 + n * (bpv + 8)`:

```
u32 n
n x bpv bytes      sign codes of R(x - c'), packed as in 4.1
n x f32            scale_i = ||x - c'||^2 / ||R(x - c')||_1  (0 when the L1 norm is 0)
n x f32            ||x||^2
```

`c'` is the row's sub-cluster centroid after int8 encode and decode (2.7).

Rotation: `B` is the largest power of two dividing `dim`, `ROUNDS = 3`,
`SEED = 0x6d76735f72727062`. Generator state
`st = SEED XOR (dim * 0x2545F4914F6CDD1D mod 2^64)`. `splitmix64(st)`:
`st += 0x9E3779B97F4A7C15`; `z = st`; `z = (z ^ (z >> 30)) * 0xBF58476D1CE4E5B9`;
`z = (z ^ (z >> 27)) * 0x94D049BB133111EB`; return `z ^ (z >> 31)` (all
mod 2^64). For each round `r` in 0..3, in this order: `dim` sign draws,
`s_r[i] = +1` when `splitmix64 & 1 == 0`, else `-1`; then a permutation
`p_r`, starting from the identity, for `i = dim-1` down to 1:
`j = splitmix64 mod (i + 1)`, swap `p_r[i]` and `p_r[j]`.

Applying `R` to `v`: `x = v`; for each round `r`: `x_i *= s_r[i]`; for each
consecutive block of `B` components, the unnormalised Walsh-Hadamard
transform of 4.2, then multiply each component by `1 / sqrt(B)` (f32); then
`y[p_r[i]] = x[i]` for every `i`, and `x = y`.

Test vector, from the code: for `dim = 64` and `v = e_0`, folding the output
as `h = 0; for each component f: h = rotl64(h, 5) XOR bits(f)` (f32 bits
zero-extended) gives `0xfe63b87c8343d685`.

Source: `rangeread/packed.rs:1-24,26-176,195-243,270-286`;
`v2/read/dense.rs:788-808`.

#### B.4.4 Query state and estimator

For a query `q`, let `r = R q` (length `P` for `rabitq1`, `dim` for
`rabitq1pr`) and `D = len(r)`.

- `lo = min_i r_i`, `hi = max_i r_i`, `delta = (hi - lo) / 15` when
  `hi > lo`, else 0.
- `L_i = clamp(round((r_i - lo) / delta), 0, 15)` (half away from zero).
  With `delta = 0` all `L_i` are taken as 0.
- `S = sum_i r_i` (unquantised), `kappa = 1 / sqrt(2 D / pi)`.
- For a code `b` (bits `b_i`): `c = popcount(b)`,
  `w = sum_{i : b_i = 1} L_i` (computed as `sum_j 2^j popcount(b AND plane_j)`
  over four bit planes packed like the codes),
  `dot = 2 (lo * c + delta * w) - S`, an estimate of `<sign(Rx), Rq>` with
  `sign` in `{+1, -1}`.

Estimates, per row with stored `n2 = ||x||^2`:

| codes | inner product `ip` | cosine | L2 ranking score |
|---|---|---|---|
| `rabitq1` | `sqrt(n2) * dot * kappa` | `dot * kappa / ||q||` (0 when `||q|| = 0` or `n2 = 0`) | `-(||q||^2 + n2 - 2 ip)` |
| `rabitq1pr` | `<q, c'> + scale_i * dot` | `ip / (||q|| sqrt(n2))` (0 when either is 0) | `-(||q||^2 + n2 - 2 ip)` |

Estimates only rank candidates. The answer's scores come from the rerank
rows (section 9.4).

Source: `index/rabitq.rs:140-163,228-275,363-470`; `rangeread/packed.rs:179-185,229-243`;
`v2/read/dense.rs:853-906`.

#### B.4.5 What an independent implementer must reproduce bit for bit

To decode and search existing files:

1. The sign vectors `a` and `b` of 4.2, exactly. Any difference rotates the
   query differently from the stored codes and silently degrades recall; no
   check detects it.
2. For `rabitq1pr`, the signs and permutations of 4.3 and the f32 value of
   the int8-decoded centroid `c'` (the anchor of the residual).
3. The bit packing of codes (4.1) and the `P` padding rule
   (`max(8, next_power_of_two(dim))`).
4. f16 to f32 conversion of rerank rows (exact by IEEE 754).

Not required bit for bit: the order of floating-point additions in the
transform, the query quantization and the scores. Those change estimates by
rounding error only, which can move a candidate across the rerank cut or
reorder exact ties. A writer whose transform rounds differently may flip the
sign bit of a component within rounding distance of 0; readers do not detect
it and the effect is bounded the same way.

#### B.4.6 `rq4` codes

Defined for `dim` a positive multiple of 64; refused on a head whose centroids are 4-bit. Each row is stored as
four bits a component of its residual to its sub-cluster's centroid, in the rotation of 4.3:

- `c'` is the sub-cluster's centroid after int8 encode and decode (2.7), `y = R(x - c')` with `R` the
  `rabitq1pr` rotation of 4.3 (orthonormal).
- `lo = min_i y_i`, `delta = (max_i y_i - lo) / 15` (0 when every `y_i` is equal),
  `L_i = clamp(round((y_i - lo) / delta), 0, 15)` (half away from zero), all 0 when `delta = 0`.

Code section, whose length MUST be exactly `4 + n * (12 + dim / 2)`:

```
u32 n
n x f32            lo
n x f32            delta
n x f32            ||x||^2 (f32)
n x dim/2 bytes    levels, component 2k in the low nibble and 2k+1 in the high nibble
```

Estimate for a query `q`, with `r = R q` and `S = sum_i r_i`:
`ip = <q, c'> + lo * S + delta * sum_i L_i r_i`; cosine `ip / (||q|| sqrt(n2))` (0 when either norm is 0);
L2 ranking score `-(||q||^2 + n2 - 2 ip)`. As with every code kind, estimates only rank candidates; the
answer's scores come from the rerank rows (9.4).

A writer of `rq4` MAY leave the object's SQ4 sections empty (`sq_len` 0): no query reads them.

To verify a section against its rerank rows: `R(v - c')` for each row's f16 vector `v` lies within
`delta / 2` of `lo + delta * L_i` in every component, up to f16 rounding, and `n2` equals `||v||^2` up to
the same rounding. `python/mvs_format/accel.py` does this, with its own implementation of the rotation checked
against 4.3's test vector.

Format 2.0-draft behaviour: written by `index/` (`--codes rq4`); `rabitq1` stays the default.

### B.5 Delta sidecar, `MVS_RRX1`

A fold that changes partition `P0` may write a delta instead of rewriting it:
an optional delta cluster object (a normal `MVS_RRC2` under a fresh partition
id, listed in the head like any other object) and one sidecar. `meta.json`
lists per base partition its deltas oldest first (`FieldMeta.deltas`, part
1); this section defines the sidecar and the merged view.

```
offset 0   8 bytes   MVS_RRX1
       8   u32       version = 1
      12   u32       base partition id
      16   u32       n
               n x u64   seq of each row of the delta object, sub-cluster then row order
           u32       m
               m x ( u32 pid, u16 sub, u32 row, u64 seq )   18 bytes each
           u64       xxh3 of every preceding byte
           8 bytes   MVS_RRX1
```

Tombstones are sorted by `(pid, sub, row)` and distinct by address (the
writer sorts by address then seq and keeps the first of each address). A
reader MUST refuse a sidecar under 36 bytes, a bad magic at either end, a
digest mismatch, a version other than 1, trailing bytes and unsorted
tombstones.

Merged view of base partition `P0` for field `F`: the rows of `P0`'s object
and of each delta object, minus every address named in any tombstone of any
of `P0`'s sidecars. A tombstone may name a row of the base or of an older
delta. A reader MUST drop a candidate whose `(pid, sub, row)` is
tombstoned before it can reach the answer. Readers on this commit ignore the
seqs.

Format 2.0-draft behaviour: an older reader that ignores
`FieldMeta.deltas` returns superseded rows with no error.

Source: `v2/segment/delta.rs:1-118`; `v2/segment/meta.rs:66-98`;
`v2/segment/reader.rs:288-357`; `v2/read/dense.rs:578-641`.

> **Required at 2.0** (7.5 item 1, feature gating): deltas need a
> required feature in `meta.json` so a reader that does not apply tombstones
> refuses the generation.

### B.6 Sorted runs, `MVS_PST2` and `MVS_IDX1`

Payload runs and id-index runs share one container. The generation lists
each run with its object, its footer's `BlockRef`, page count, row count and
first and last id; the order of `payload_runs` and `id_runs` in `meta.json`
is lookup order, newest first (part 1).

#### B.6.1 Container

```
offset 0   8 bytes   MVS_PST2 or MVS_IDX1
       8   u32       version = 1
      12   u8        kind: 1 payload, 2 id index
      13   u8        level (0 for a fold's run, 1 after a merge)
      14   u16       reserved, written 0
      16   page*
           footer
           u32       footer_len (bytes of the footer)
           u64       xxh3 of every preceding byte
           8 bytes   the magic again
```

Page: `u32 n`, then `n` rows in strictly increasing id order. The writer
closes a page before a row that would take the page (count included) past
16,384 bytes, unless the page is empty; a single row larger than that is a
page of its own.

Footer:

```
u32 pages
pages x ( str16 first_id, u64 off, u32 len, u32 rows, u64 xxh3 of the page )
str16 last_id
u64 rows
u64 frontier
```

A reader MUST refuse a footer with trailing bytes, a page count above
`footer length / 26`, or page `first_id`s that are not strictly increasing.
fsck additionally checks magics, version, the trailer digest, contiguous
pages from offset 16, each page digest and row count, and global id order.
Rows are strictly increasing across the whole run, so an id appears at most
once per run.

Source: `v2/segment/runs.rs:1-48,130-157,225-345,385-412,512-566`.

#### B.6.2 Payload rows

```
str16 id
u64   seq        WAL seq of the op that produced the row
u8    kind       0 row, 1 patch, 2 tombstone
u32   len
len bytes        zstd frame of the JSON payload; len = 0 for a tombstone
```

`kind 0`: the id's whole merged payload, serde_json bytes of a JSON object
(keys sorted; the build's serde_json has no `preserve_order`), compressed by
zstd level 3. `kind 2`: the id was deleted at `seq`; a reader MUST refuse a
tombstone with `len` other than 0. `kind 1`: writers MUST NOT write it (the
encoder refuses). The reader accepts it and merges patch rows from newer
runs onto the next older kind 0 row; a patch with no row below it yields no
payload. Any other kind byte is refused.

A reader decompresses with a streaming zstd decoder (so concatenated frames
decode). No codec byte exists.

Source: `v2/segment/runs.rs:21-27,56-74,159-191,446-475`; `v2/read/payloads.rs:96-157`;
`server/mvs/shard-rs/Cargo.lock` (`serde_json` dependencies).

> **Required at 2.0** (7.5 extension point "a codec byte per payload page,
> and a payload `encoding` tag"): zstd and JSON are implied by the magic.
> The reserved `u16` at offset 14 is not checked by any reader (7.5 "check
> reserved bytes are zero").

#### B.6.3 Id-index rows

```
str16 id
u64   seq
u8    kind       0 live, 2 tombstone (1 is refused)
u16   n          0 for a tombstone (a reader MUST refuse otherwise)
n x ( u16 field ordinal, u32 pid, u16 sub, u32 row )   12 bytes each
```

The field ordinal is `FieldMeta.ordinal` (part 1). `(pid, sub, row)` is a
`RowAddr`: the object whose head `src_key` is `pid/<pid>`, its sub-cluster
`sub` in object order, row `row` in that sub-cluster. It stays valid while
the object is carried. To turn it into a head ordinal: find the object index
`o` of `pid`; the ordinal is `first(o) + sub`, where `first(o)` is the first
cluster of object `o` (the group's `first` in a v5 head), and the address is
invalid when `sub` is not below the object's cluster count.

Source: `v2/segment/runs.rs:21-31,187-208,476-505`; `v2/segment/cluster.rs:22-31`;
`v2/segment/reader.rs:204-238`.

#### B.6.4 Lookup by id

For each run in lookup order: skip it when the id is outside
`[first_id, last_id]` (from `meta.json`); read and cache its footer through
the footer `BlockRef`; pick the last page whose `first_id <= id`; fetch that
page through its footer digest; scan rows in order, stopping at the first id
greater than the target. The first run holding a kind 0 row or a tombstone
decides (with patches applied as in 6.2).

Source: `v2/segment/runs.rs:139-151,428-444`; `v2/segment/reader.rs:187-204,529-543`;
`v2/read/payloads.rs:96-157`.

### B.7 Postings

Postings are per (payload path or part name, vector field). Every row they
name is a head ordinal pair `(cluster, row)` of **this generation's** head of
that vector field, so postings are valid only with the head the same
generation lists. They hold only rows that have that vector field; the
writer builds them over every live row of the field.

#### B.7.1 Parts, names and kinds

`meta.json` maps a name to a set of parts, one per vector field. A part has a
kind (JSON string, snake case) that decides its objects:

| `kind` | Objects | Meaning |
|---|---|---|
| `keyword` | `dir` (`MVS_RRD1`) + `body` (`MVS_RRK1`) + `footer` | value to row set |
| `numeric` | `body` (`MVS_RRN1`) + `footer` | values sorted, 16 bytes an entry |
| `presence` | `dir` + `body` + `footer`, one value `""` | rows where the path is present and not null |
| `datetime` | `body` (`MVS_RRS1`) + `footer` | scalar strings sorted by bytes |
| `tokens` | `dir` + `body` + `footer` | word stem to row set |

Names. A payload path never starts with `.`, so these cannot collide:

| Name | Kind | Holds |
|---|---|---|
| `<path>` | `keyword` or `numeric` | the path's main part |
| `.rows` | `presence` | every live row of the vector field, with `opaque` and `complete` |
| `.presence.<path>` | `presence` | non-null rows at the path, with a `census` |
| `.str.<path>` | `keyword` | string and bool scalars of a path whose main part is numeric |
| `.datetime.<path>` | `datetime` | the path's scalar strings |
| `.tokens.<path>` | `tokens` | word stems of the path's strings |

Any other kind string fails JSON decode of `meta.json`. A reader MUST refuse
a part whose objects do not fit its kind (a range against a keyword part, an
equality against a numeric part) with `UnknownTag`.

Source: `v2/segment/meta.rs:123-222`; `v2/segment/postings.rs:311-368`;
`v2/segment/reader.rs:545-635`.

#### B.7.2 Keyword directory, `MVS_RRD1`

```
8 bytes   MVS_RRD1
u32       n
n x:
  str16   value
  u32     total          rows holding the value
  u64     region_off     offset of the value's row set in the MVS_RRK1 body
  u64     region_len     length of that row set
  u32     list_len       length of that row set (equal to region_len)
  u64     list_xxh3      xxh3 of that row set
u64       xxh3 of every preceding byte
```

Entries MUST be sorted by value bytes and distinct; readers binary-search.
The writer omits values with no rows; readers also skip `total = 0`. A
reader MUST refuse a directory under 20 bytes or with a digest mismatch.
There is no version field. The layout and field names are inherited from the
retired `MVS_RRA1` attribute object (section 11), which is why the region
length appears twice.

Source: `rangeread/format.rs:986-1063`; `v2/segment/postings.rs:614-668`;
`v2/read/overlay/postings.rs:663-680,683-694`.

#### B.7.3 Keyword row sets, `MVS_RRK1`

```
8 bytes   MVS_RRK1
u32       version = 1
u32       reserved, written 0
per value, in directory order:
  u64     n
  n x u64 ordinal = (head cluster << 32) | row, strictly increasing
footer:
  u32     values
  values x ( u64 off, u64 n, u64 xxh3 of the section )
u32 footer_len, u64 xxh3 of every preceding byte, MVS_RRK1
```

A reader fetches one value's section as the `BlockRef`
`(body, region_off, list_len, list_xxh3)` taken from the directory, and MUST
refuse a section whose length is not `8 + 8n`. When a query needs more than
16 values it may instead fetch the whole body through its `ObjRef` and slice
sections by the directory, checking each section's digest. The query path
never reads the `MVS_RRK1` header, footer or trailer; fsck checks them
against the directory.

Source: `v2/segment/postings.rs:1-17,593-751`; `v2/segment/reader.rs:258-266`;
`v2/read/overlay/postings.rs:80-82,697-744`.

#### B.7.4 Numeric column, `MVS_RRN1`

```
8 bytes   MVS_RRN1
u32       version = 1
u32       reserved, written 0
page*:    u32 n, n x ( f64 value, u32 head cluster, u32 row )      16 bytes an entry
footer:
  u32     pages
  pages x ( f64 first, f64 last, u64 off, u32 len, u32 n, u64 xxh3 of the page )   40 bytes
  u32     clusters                                   = the head's n_clusters
  clusters x ( f64 min, f64 max )                     (+inf, -inf) for a cluster with no value
  u64     entries
u32 footer_len, u64 xxh3 of every preceding byte, MVS_RRN1
```

Entries are sorted by `(value by IEEE totalOrder, cluster, row)` and paged
1,023 entries a page (`(16384 - 4) / 16`); the last page may be shorter. NaN
is refused at write. A reader fetches the footer through the part's `footer`
`BlockRef`, MUST refuse trailing bytes or counts that cannot fit, selects
pages whose `[first, last]` overlaps the condition, fetches each page through
its digest, MUST refuse a page whose length is not `4 + 16n`, and keeps
entries the condition admits (inclusive or exclusive bounds, IEEE
comparisons).

Per-cluster min and max: written, decoded, and returned by the reader's plan
(`clusters_for`), but no query path on this commit uses them to prune.

Format 2.0-draft behaviour: the value type is f64 only. Integers above 2^53
lose identity. `-0.0` and `+0.0` sort apart (totalOrder) but compare equal
in conditions. There is no date type; date strings go to `MVS_RRS1` (7.5).

Source: `v2/segment/postings.rs:18-31,56-308`; `v2/segment/reader.rs:604-633`;
`v2/read/overlay/postings.rs:845-894`.

> **Required at 2.0** (7.5 item 7, typed postings): add a `value_type` to
> the footer and specify the semantics with test vectors. The reserved `u32`
> in `MVS_RRK1`, `MVS_RRN1` and `MVS_RRS1` headers is not checked anywhere
> (7.5 extension point, reserved bytes).

#### B.7.5 Sorted strings, `MVS_RRS1`

```
8 bytes   MVS_RRS1
u32       version = 1
u32       reserved, written 0
page*:    u32 n, n x ( str16 string, u32 head cluster, u32 row )
footer:
  u32     pages
  pages x ( str16 first, str16 last, u64 off, u32 len, u32 n, u64 xxh3 of the page )
  u64     entries
u32 footer_len, u64 xxh3 of every preceding byte, MVS_RRS1
```

Entries are sorted by `(string bytes, cluster, row)`; strings are at most
1,024 bytes. A page holds at least one entry and grows while
`4 + sum(10 + len) <= 16384`. A reader selects pages by `first` and `last`
for a lexicographic range or prefix and tests every string itself.

Source: `v2/segment/postings.rs:33-49,369-591`; `v2/read/overlay/postings.rs:766-843`.

#### B.7.6 What the writer posts

Per live row of vector field `F`, from its payload JSON:

**Paths.** The writer walks object keys from the top. A key that is empty or
contains `.` is skipped. A path is keys joined by `.`. An object value at
depth below 4 (top-level keys are depth 0) is descended; an object at depth 4
is recorded as capped. An array holding at least one object is a *crossing*
path: nothing is posted at or under it. Every other value (null, bool,
number, string, an array without objects) is a leaf. Crossing and capped
paths together are the `opaque` list of `.rows`.

**`.rows`**: every live row of `F`, value `""`; `opaque` as above;
`complete = true` when the leaf and object paths outside crossing paths
number at most 256.

**`.presence.<path>`**: for the first 256 such paths by name. Value `""`
holds rows where `resolve_path(payload, path)` (7.7) gives a value other than
null. `census` counts rows by the JSON type found there (`null`, `string`,
`number`, `bool`, `object`, `array`, plus `array_nonstring` for arrays with
any non-string element); missing rows are not counted. Counts are upper
bounds after a postings delta; a zero is exact.

**Main part `<path>`**, for each selected path. Selected paths: the paths in
the namespace's `postings-fields.json` that the data holds, in its priority
order, at most 64; with no such file, the first 64 leaf paths by name.
- If at least one row has a JSON number at the path and no row has an array
  there: `numeric`, one entry per row holding a number, value
  `serde_json::Number::as_f64`. Then `.str.<path>` (`keyword`) holds the
  rows whose value is a string (as is) or a bool (`true`/`false`), unless one
  of those strings is over 128 bytes.
- Otherwise `keyword`: values from `facet_values` (strings as is, bools as
  `true`/`false`, numbers as serde_json prints them; for an array, each
  distinct scalar element once per row; null and objects give nothing). If
  any value is over 128 bytes the path gets no keyword part at all.

**`.datetime.<path>`**: rows whose value is a scalar string, when every such
string is at most 1,024 bytes and either the path has more than 256 distinct
strings or it got no keyword main part.

**`.tokens.<path>`**: when some row holds a scalar string of two or more
word tokens: each row under each stem of its string. Tokens are maximal runs
of Unicode alphanumerics, lowercased; the 127 English stopwords of
`ENGLISH_STOPWORDS` are dropped; stems are `rust-stemmers` 1.2 English
(Porter2).

A path with no main part, or a filter shape the parts cannot answer exactly,
is answered by scanning payload runs (7.8).

Source: `v2/write/segment_sink.rs:24-34,104-133,731-811,813-860,1180-1386`;
`v2/read/overlay/mod.rs:309-334`; `v2/segment/meta.rs:170-215`;
`filter.rs:2139,2269-2294`.

#### B.7.7 Filter semantics the postings reproduce

The reference semantics are `crate::filter::matches_filter` on the payload
JSON. Postings MUST give exactly the rows that function admits, or the
reader MUST scan. The rules a second implementer needs:

- **Path resolution** (`resolve_path`): split the path on every `.`; descend
  only through objects (an array or scalar mid-path resolves to missing).
  There is no escaping; a key containing `.` is unreachable by a dotted
  path. A condition on a dotted path also collects `extras`
  (`resolve_path_multi`): the same walk, but an array mid-path applies the
  remaining path to each element, and an array leaf contributes each element.
  A non-dotted key uses the top-level value only.
- **Null**: `is_null` holds when the value is missing or JSON null and every
  extra is null. `exists` is its complement. An empty array is present.
- **Equality** (`match.value`, `match.any`, `match.except`) uses `coerce_eq`:
  JSON equality; else both sides coerce to f64 (a number, or a string that
  parses as f64 after trimming) and compare equal; else both coerce to bool
  (a bool, or `"true"`/`"false"` case-insensitively after trimming) and
  compare equal. An array value matches when any element does (`except`:
  when none does). So `7`, `7.0` and `"7"` are equal. The reader applies
  `coerce_eq` between the literal and each directory string; a numeric main
  part answers a coercible literal as the range `[x, x]` plus the `.str.`
  part.
- **Numeric range** (`range` with number bounds): only a JSON number value
  (or a number reached through `extras`) can match. A numeric string value
  never matches a numeric range. Bounds `gte`, `gt`, `lte`, `lt`.
- **String range** (every bound a string that does not parse as f64): a
  string value compares by bytes against each bound (the datetime rule for
  ISO-8601 strings). A number value is tested numerically with the string
  bounds ignored, so it matches; the reader leaves that case to the scan.
- **Strings**: `match_text` is a substring test on a scalar and an exact test
  on a flat array element (case-insensitive unless `case_sensitive`);
  `match_prefix` and `match_suffix` lowercase both sides; `match_words`
  requires every stem of the query among the value's stems.
- **Geo**: a point is an object with numeric `lat` and `lon`; the reader
  answers it from the `<path>.lat` and `<path>.lon` numeric columns joined by
  row, then applies the scan's geometry.

Source: `filter.rs:1971-2032,3237-3300,3302-3660`;
`v2/read/overlay/postings.rs:1-48,84-90,236-470,1012-1240`.

> **Required at 2.0** (7.5 item 7): these semantics live in code. Publish
> them with test vectors, including the coercion and null rules above.

#### B.7.8 When postings stand for the namespace

A filtered search under vector field `F` resolves the filter against `F`'s
parts. If any leaf cannot be answered exactly (no part, a census that rules
the shortcut out, more than one predicate in one condition, an unsupported
shape), the whole filter falls back to a walk of the payload runs, evaluating
7.7 on every untouched live row, then the id runs map the matching ids to
row addresses. For counts and facets across the namespace, a reader uses only
vector fields that every live row has (`counts.per_field[F] == counts.rows`).

Source: `v2/read/overlay/postings.rs:17-32,622-660,1546-1557`;
`v2/read/search/filtered.rs:187-215`.

#### B.7.9 Optional objects that save round trips

Three optional objects let a filtered query score its rows in one round trip after `meta.json`. Each is a
second copy of what the postings and code sections already hold, so a reader that ignores them answers the same
query with one or two more round trips. They are listed in the part's `copies` (A.3.1) or, for the footer copy,
named by key only.

**Keyword code copies.** For each value of a keyword part holding at most a writer-chosen share of the field's
rows (`index/` copies values with at most 1/8 of them), a region of the `.qcp` body:

```
u32 n
n x u64            ordinals (head cluster << 32 | row), ascending: exactly the value's MVS_RRK1 row set
code section       the n rows' codes in the field's `codes` layout (4.1, 4.3 or 4.6), in ordinal order
```

`copies.dir` (the `.qdir`) is an `MVS_RRD1` directory (7.2) of the copied values: each entry's
`region_off`/`region_len` is the region in the body, `list_len` equals `region_len` and `list_xxh3` is the
region's xxh3. A reader whose code budget covers the region reads it instead of the row set and the probed
clusters' code sections, and estimates every row of the value.

**Numeric code column.** For a numeric part, a `.qcp` body holding, for each page of the `MVS_RRN1` object in
order, a code section of that page's rows in the page's order. `copies.dir` is its page table:

```
u32 pages          equal to the MVS_RRN1 footer's page count
pages x (u64 off, u32 len, u64 xxh3)
u64 xxh3           of every byte before it
```

A range read fetches the code pages of the numeric pages it reads and estimates exactly the rows in range.

**Numeric footer copy.** `rr/<field>/num/<attr>.foot` under the generation's directory holds the bytes of the
part's `footer` BlockRef, so a reader that derives the key (A.2.2) reads the footer beside `meta.json`. A reader
checks it against the BlockRef's length and xxh3.

Verification, as `python/mvs_format/accel.py` does it: each copied region's ordinals equal the value's row set; each
copied or column code equals, byte for byte, the code of the same row in its cluster's code section; the column
has one page per numeric page with the same rows; the footer copy equals the footer.

Format 2.0-draft behaviour: written by `index/`; the MVS shard neither writes nor reads them.

### B.8 BM25 files

A BM25 field's index is a tantivy 0.22 index stored file by file: each
tantivy file is an immutable blob listed in `meta.json` as
`(tantivy file name, ObjRef)`. Schema: `point_id` as `STRING | STORED`, and
`text` indexed as the field's analyzer says (below); one document per live row
whose top-level field is a JSON string. There is no MVS envelope, magic or
version; the bytes are tantivy's.

**Analyzers.** A field's record names its analyzer (A.3.1 `bm25[F].analyzer`),
and the index's schema names the matching tokenizer. A reader checks one
against the other before any query is parsed and refuses a mismatch, so text
is never queried with other terms than it was indexed with. Each name is a
frozen definition: a changed chain takes a new name.

| `analyzer` | `text` field options | tokenizer name in the schema | chain |
|---|---|---|---|
| absent (default) | tantivy's `TEXT` | `default` | tantivy's default: split on non-alphanumerics, drop tokens over 40 bytes, lowercase |
| `"english"` | indexed with frequencies and positions, not stored | `mvs_english` | `SimpleTokenizer` (split on non-alphanumerics), `RemoveLongFilter(40)`, `LowerCaser`, the stopword list below removed, then tantivy's `Stemmer(English)` (Snowball English) |

The `english` stopword list, 127 words, compared after lowercasing and before
stemming:

```
i me my myself we our ours ourselves you your yours yourself yourselves he him his himself she her hers herself it
its itself they them their theirs themselves what which who whom this that these those am is are was were be been
being have has had having do does did doing a an the and but if or because as until while of at by for with about
against between into through during before after above below to from up down in out on off over under again further
then once here there when where why how all any both each few more most other some such no nor not only own same so
than too very s t can will just don should now
```

A query is tokenized by the same chain. A query whose every term the chain
removes (`the and of`) has no terms and is refused, as an empty query is.

A build that predates the key ignores it and then refuses an `english` index
at open, because the schema differs from the one it builds; so a rollback
refuses BM25 on those fields and never ranks them with the wrong tokenizer.

**Declared fields with no index.** `bm25_declared` (A.3.1) lists a field whose
text is stored and not yet indexed. A search that names no field MUST NOT answer
from `bm25` alone while one is listed with a reason: it reads that field's text
from the payload rows, or it refuses. A build that predates the key ignores it
and answers from the indexed fields.

Source: `v2/segment/bm25.rs:1-55`; `server/mvs/shard-rs/Cargo.toml:45`.

> **Required at 2.0** (7.5 extension point "a BM25 container header with
> magic, version and an analyzer descriptor").

### B.9 Search procedure

#### B.9.1 Objects read, in order, for one dense query on field `F`

| Step | Reads | Check |
|---|---|---|
| 1 | head through `fields[F].head` (1 MiB ranges above 1 MiB) | whole-object digest, own trailer, version, tags |
| 2 (v5 only) | fine rows of the opened groups, one range per group | each row's digest; length |
| 3 | code section of each probed cluster, in parallel | `code_xxh3` |
| 3 (same round trip) | every sidecar of each probed cluster's base partition | sidecar `ObjRef` digest and own trailer |
| 4 | rerank rows of the kept candidates, nearby rows merged | length only (no digest exists per row) |
| 5 (when needed) | payload run footers and pages for hydration or a tail filter | footer and page digests |

A filtered query adds, before step 2, the postings parts of section 7
(directories, row sets, numeric footers and pages, string footers and pages),
or the payload and id runs for a scan.

Source: `v2/read/dense.rs:1-26,257-417,644-928,930-1017`.

> **Required at 2.0** (7.5 extension point, object versions and digests):
> rerank rows and fine-row ranges are length-checked only, and the cluster
> object's own header is never read on this path.

#### B.9.2 Unfiltered probe

1. Decode the head. Reject a query whose length differs from `dim`.
2. Budget: if the caller gave neither `nprobe` nor a byte budget, the budget
   is `fields[F].code_budget` when present, else
   `13,600,000 * max(1, sqrt(rows / 1e6))` bytes with `rows` the head's
   total rows.
3. Version 5: score every group's coarse centroid (dot product for cosine and
   IP, negative squared L2 otherwise), and open groups best first while the
   sum of their `code_bytes` is below `budget * 6` (at least one). Read their
   fine rows. The expanded cluster list keeps head ordinals.
4. Score every listed cluster's centroid with the probe score of 2.8, best
   first. Take clusters in that order while the running sum of `code_len`
   is below the budget (the cluster that crosses is taken). With an explicit
   `nprobe` and no budget, take the first `nprobe`.
5. Fetch the code sections and the sidecars (step 3 of 9.1). Estimate every
   row (4.4). Drop rows whose `(pid, sub, row)` is tombstoned (section 5).
6. Keep the best `max(rerank, k)` estimates, `rerank` defaulting to 512.
7. Rerank (9.4).

Source: `rangeread/mod.rs:64-80`; `rangeread/reader.rs:173-175,571-593`;
`v2/read/dense.rs:53-77,328-417,644-928`.

#### B.9.3 Filtered vector query

1. Resolve the filter to a row set of head ordinals under `F` (section 7),
   or by scan through payload runs and id runs (7.8). A two-level head is
   expanded in full first (every group's fine rows), because ordinals index
   the full cluster list.
2. Rows touched by the WAL tail are judged on their tail payload (part 1);
   untouched rows use the generation.
3. Plan:
   - empty set: no segment read;
   - at most 2,048 rows (**Exact**): skip code sections; fetch the sidecars of
     the named rows' partitions, drop tombstoned rows, then rerank exactly
     those rows;
   - more (**Masked**): probe as in 9.2, restricted to clusters that hold at
     least one row of the set, continuing past the budget until the probed
     clusters hold at least `max(rerank, 16k)` rows of the set; estimate,
     drop tombstoned rows, keep only rows in the set, keep the best
     `max(rerank, k)`, rerank.
4. A row ordinal naming a cluster past the head or a row past its cluster's
   `n` is a corrupt object: the reader refuses with `DigestMismatch`.

Source: `v2/read/search/filtered.rs:1-35,90-270`; `v2/read/dense.rs:138-162,654-772`.

#### B.9.4 Rerank and answer

For each candidate `(cluster c, row r)` read the rerank row at
`rerank_off(c) + r * row_bytes(c)` in object `object(c)`. Decode the f16
vector and id (3.2). Score with the final score of 2.8 in f32. Sort by score
descending, ties by id bytes ascending. Merge with the WAL tail's rows (scored
exactly from their f32 vectors) and cut to `k` with the same order. Reading
adjacent rows in one range (this reader merges rows at most two strides apart
and at most 1 MiB a range) is an optimisation with no format effect.

Source: `v2/read/dense.rs:46-48,164-176,421-576,930-1017`; `v2/read/mod.rs:105`.

### B.10 Multi-vector field, `MVS_MVF1`

A multi-vector (late interaction) value holds one vector per token or image patch, as ColBERT and ColPali make
them. In the log it is `WireVec` `Multi` (A.3.3.2). In a generation, each multi-vector field is one `MVS_MVF1`
object holding every live row's tokens for that field, in two encodings: `tok8`, which a search scores, and
`tok32`, the exact floats. A generation that changes the field writes a new object; one that does not carries the
base's object by name. A generation with no live row holding the field has no object for it.

Unlike a dense field, a multi-vector field has no head, no clusters, no technique tags and no entry in `fields` or
in the id runs: the object and its record under `multi` (A.3.1) are all of it.

Every `Source:` line in B.10 is at `09443f53cd6`, the commit this section was
read from. Source: `v2/segment/multi.rs:1-48`; `v2/segment/writer.rs:574-620`;
`v2/write/segment_sink.rs:784-858`.

#### B.10.1 Key and record

The object's key is `P/blobs/mv/<field>/<gen_id>.mvf`, `<field>` escaped as A.2.3 says and `<gen_id>` the
generation that wrote it. The key is listed in `blobs` with its size and digest, like any other blob, so a carried
object keeps the key of the generation that first wrote it.

`meta.json` records the field under `multi` (A.3.1) as a `MultiRef`:

| field | JSON type | meaning |
|---|---|---|
| obj | ObjRef | the whole object |
| docs | integer | rows holding the field: the directory's entry count, and the header's |
| tokens | integer | tokens held, summed over the rows |
| floats | integer | f32 values held, `sum(n_tokens * dim)` |
| dir | BlockRef | the directory section |
| tok8 | BlockRef | the `tok8` section |
| tok32 | BlockRef | the `tok32` section |

The three `BlockRef`s name ranges of `obj.key` and carry each range's xxh3-64. A reader fetches the sections it
needs through them (B.1.2).

Source: `v2/keys.rs:277-285`; `v2/segment/meta.rs:231-276`.

#### B.10.2 Layout

All integers little-endian.

| Offset | Size | Type | Field | Notes |
|---|---|---|---|---|
| 0 | 8 | bytes | magic | `MVS_MVF1` |
| 8 | 4 | u32 | version | 1 |
| 12 | 4 | u32 | reserved | written 0, not read |
| 16 | 8 | u64 | docs | directory entries |
| 24 | | | directory | `docs` entries, below |
| | | | `tok8` section | every document's `tok8` rows, in directory order |
| | | | `tok32` section | every document's `tok32` rows, in directory order |

The object has no trailer; `obj.xxh3` and the three section digests are its integrity.

One directory entry:

| Size | Type | Field |
|---|---|---|
| 2+n | str16 | id: the document id |
| 4 | u32 | dim: this document's token dimension |
| 4 | u32 | n_tokens |
| 8 | u64 | off8: byte offset of its rows inside the `tok8` section |
| 8 | u64 | off32: byte offset of its rows inside the `tok32` section |
| 8 | u64 | xxh3-64 of its `tok32` rows |

Entries are sorted by id bytes, with no repeats. Rows are packed: the first entry has `off8 = off32 = 0`, and each
next entry's offsets are the previous one's plus its row bytes. The dimension is per document. The write path does
not check a row's dimension against the field's, so a fold never refuses a row for it; a search refuses a query
whose dimension differs from a row it scores (B.10.5).

A `tok8` row, `4 + dim` bytes: the token's `amax` as f32, the largest absolute value of its components, then `dim`
int8 values `q_j`. A `tok32` row, `4 * dim` bytes: the `dim` f32 components as given.

`q_j` is computed in f32 as `x_j / amax * 127`, in that order, rounded to the nearest integer with halves away from
zero (Rust `f32::round`; rounding halves to even gives other bytes), clamped to [-127, 127]. When `amax` is 0 every `q_j` is 0.
`amax` is a running `max` from 0 that skips NaN, and a NaN `q_j` becomes 0. These `tok8` rows are byte for byte
the rows of the shard's v1 token segments (`tok8.bin`).

A writer MUST refuse: a document with no tokens, tokens of 0 dimensions, tokens of different lengths in one
document, ids out of order or repeated, an id over 65,535 bytes, and a section over 4 GiB (`u32::MAX` bytes).

Source: `v2/segment/multi.rs:16-40,84-110,136-209`; `index/multivec.rs:70-110`.

#### B.10.3 Reading

A reader:

- MUST check `obj` against the object's bytes before decoding the whole object, and each section against its
  `BlockRef` before decoding the section.
- When it reads the header, MUST refuse a magic other than `MVS_MVF1`, a version other than 1, and a `docs`
  different from `multi[F].docs`.
- MUST refuse a directory whose ids are not strictly increasing, whose entries are not packed in order, with a 0
  `dim` or `n_tokens`, with bytes left after `docs` entries, or whose rows do not cover the `tok8` and `tok32`
  sections exactly.
- MUST check a document's `tok32` rows against the entry's xxh3 before using them.

The shard's search path reads only the directory and the `tok8` section (two ranged reads, both digest-checked),
never the header or the `tok32` section, so on that path the version is not checked (B.12). The fold and get-by-id
paths read `tok32`.

Source: `v2/segment/multi.rs:212-354`; `v2/read/overlay/runs.rs:140-175`.

#### B.10.4 Writing and folding

A fold that changes the field (an upsert carrying it, or a changed id the object holds) rewrites the whole object:
the base's rows of unchanged ids copied byte for byte, each upserted row's tokens encoded, deleted ids left out. An
upsert that does not name the field keeps the row's tokens. A fold that changes nothing in the field carries the
object by name and checks it against the base's `blobs` record.

Source: `v2/write/segment_sink.rs:784-858`; `v2/segment/writer.rs:574-620`.

#### B.10.5 Search

A multi-vector search is exhaustive MaxSim, with no candidate stage. A row's score is the sum over query tokens of
the best cosine between that query token and any of the row's tokens:

    score(Q, D) = sum over i of max over j of cos(q_i, d_j)

- A row in the generation, untouched by the log above it, scores its `tok8` rows: each row's int8 values, as f32,
  stand for the token. Cosine ignores the row's `amax`.
- A row the log gave tokens for the field scores those exact f32 tokens.
- Results are ordered by score descending, then by id bytes ascending.

The scores are f32 and their order of operations is part of the result, so a reader that wants the shard's scores
bit for bit computes them this way: `dot(a, b)` keeps eight f32 lane sums over the whole chunks of eight
components (lane `k` adds `a[8c+k] * b[8c+k]`, a multiply and then an add, with no fused multiply-add), adds the
lanes left to right, then adds the remaining components one at a time; a norm is `sqrt(dot(v, v))`; `cos(a, b)` is
`dot(a, b) / (|a| * |b|)`, or 0 when that product is 0; each query token's best is the largest cosine (a NaN never
wins), and the score adds the bests in query token order, from 0. A query whose dimension differs from a scored
row's is refused.

`conformance/mvf1/` holds an object and its scores written by the shard's own code, with the rounding edges of
B.10.2.

Source: `v2/read/search/multi.rs:1-60,64-150`; `index/multivec.rs:744-787`; `index/simd.rs:11-48,365-377`.

#### B.10.6 Technique tags and candidate generators

`MVS_MVF1` carries no tags. The multi-vector keys of the tag registry (`candidates`, `tokens`, `token_pooling`,
`modality`, `candidates_version`, `plaid_centroids`, `plaid_coarse`, `max_doc_tokens`; B.2.2) belong to the
range-read multi-vector layout (`MVS_MVH1` heads), an approximate candidate generator for fields too large to scan.
No v2 generation names that layout (B.11). Of `candidates`, `plaid` is built: its head writer tags `plaid` and its
reader reads only `plaid`. `muvera` is a registered value with no encoder anywhere in the shard, and the head reader
refuses a head tagged `muvera` by name, so no reader serves it today. MUVERA as a candidate stage over an
`MVS_MVF1` field is specified in B.10.7, recorded in the field's `MultiRef` rather than in a tag.

Source: `rangeread/tags.rs:37-58`; `rangeread/mv.rs:44,212-222,923`.

#### B.10.7 MUVERA candidates

MUVERA (Dhulipala et al., "MUVERA: Multi-Vector Retrieval via Fixed Dimensional Encodings", 2024) turns a
multi-vector into one dense vector, its fixed dimensional encoding (FDE), whose inner product with a query's FDE
approximates their MaxSim. A dense index over the FDEs finds candidates, and MaxSim (B.10.5) ranks them, so a field
too large to scan exhaustively still answers with exact MaxSim scores on the rows it ranks.

Status: specified here, with two implementations that agree bit for bit (`python/mvs_format/muvera.py`,
`index/src/muvera.rs`, pinned by `conformance/muvera/vectors.json`). No generation writer emits it yet. The shard
plans a MUVERA stage that produces FDEs equal to these, checked against the same vectors.

**The record.** A field with a MUVERA stage carries, in its `MultiRef`:

```
"candidates": { "technique": "muvera", "version": 1, "field": string,
                "dim": u32, "k_sim": u32, "d_proj": u32, "reps": u32,
                "seed": u64, "fill_empty": bool }
```

`field` names an ordinary dense field of the same generation (in `fields`, written as B.2 to B.6 describe, metric
inner product) that holds each row's document FDE under the row's id. A reader that does not know `candidates`, or a
`technique` or `version` it does not know, ignores the record and scores exhaustively; the answer is then exact, and
a MUVERA answer differs from it only by the candidate stage's recall.

**The encoding.** `dim` is the token dimension, `2^k_sim` the clusters a repetition splits tokens into (`k_sim` at
most 8), `d_proj` the coordinates a token is projected to (0 keeps all `dim`; write `B` for `d_proj`, or `dim` when
it is 0), `reps` the repetitions. The FDE has `reps * 2^k_sim * B` f32 values: block `(r, c)` holds coordinates
`(r * 2^k_sim + c) * B` up to the next block.

Every random choice is one bit:

```
sign(tag, r, a, b) = +1 if xxh3_64(tag u8 | r u32 | a u32 | b u32, seed) & 1 == 0, else -1
```

over the 13 bytes `tag`, then `r`, `a` and `b` little-endian, with xxh3-64's seeded variant. Tag 1 is SimHash (`a`
the bit `j` in `[0, k_sim)`, `b` the coordinate `i` in `[0, dim)`), tag 2 the projection (`a` the output coordinate
`p` in `[0, d_proj)`, `b` the coordinate `i`).

For each repetition `r` and each token `x` (f32):

1. `h_j = sum over i of sign(1, r, j, i) * x_i`, accumulated in f64 left to right over `i`. The token's cluster is
   `c = sum over j of (h_j > 0) << j`.
2. Its projection: `y_p = f32(sum over i of sign(2, r, p, i) * x_i)`, the sum in f64 left to right, rounded to f32
   once. With `d_proj = 0`, `y = x`.
3. A **query** block `(r, c)` is the sum of its cluster's `y`, added in f32 in token order. A cluster with no tokens
   is zeros.
4. A **document** block `(r, c)` is that sum divided by the cluster's token count (f32). A cluster with no tokens is,
   with `fill_empty`, the `y` of the token whose cluster is nearest to `c` in Hamming distance (ties to the earliest
   token), and zeros otherwise.

Every sum has a fixed order, so implementations agree to the bit.

**The read.** Encode the query, probe `candidates.field` for the rows whose FDE has the largest inner product with
it, and rank those rows by MaxSim (B.10.5). A reader MUST score exhaustively instead when
`fields[candidates.field].rows` differs from `multi[F].docs`: the FDEs then do not cover the field, for example after
a fold by a writer that does not maintain them. A reader MUST score the log's rows above the generation exactly, since
they have no FDEs.

Recall at a candidate count is the writer's tuning; the paper reports `k_sim` 4 to 6, `d_proj` 8 to 16 and `reps` 10
to 20 at ColBERT's dimension 128. `python/tests/test_muvera.py` checks that on 150 random documents MUVERA with 20
candidates returns the exact MaxSim top hit.

Source: this repository, not the shard: `python/mvs_format/muvera.py`, `index/src/muvera.rs`,
`index/tests/muvera_vectors.rs`.

### B.11 Objects that v2 generations do not list

Defined in the source tree, never named by a v2 `meta.json`: `MVS_RRA1`
(attribute regions with copied SQ4 rows, plan 4.30), `MVSPST01` and
`MVSPSI01` (the v1 range-read payload store, read by the `v2/cold` bench
path), `MVS_MVH1` (multi-vector heads), `LIRE_P` partition blobs and the
`MVS_SNAP` family (v1, `MSF-SPEC.md`). Sparse fields are refused by the v2
compactor and converter, so a sparse value lives only in the log. A v2
generation holds dense fields (B.2 to B.5) and multi-vector fields (B.10).

Source: `rangeread/format.rs:986-989`; `rangeread/payload.rs:41-44`;
`rangeread/mv.rs:44`; `v2/cold/mod.rs:30-35`; `v2/write/segment_sink.rs:43-45`.

### B.12 Required at 2.0, by 7.5 item

| 7.5 item | Gap in this part | Sections |
|---|---|---|
| 1 feature gating | deltas readable by a reader that ignores them | 5 |
| 2 schema in durable data | head metric from compactor config, unvalidated | 2.8 |
| 4 relative blob keys | absolute keys in the head object table | 2.3 |
| 6 quantizer in the files | `rabitq1` uses the `rand 0.8` ChaCha8 stream and `gen_bool`; seeds, rounds and centroid formulas absent from files | 2.7, 4 |
| 7 typed postings | f64-only numeric, no `value_type`, filter semantics in code | 7.4, 7.7 |
| extension: versions on the query path | runs, row sets, columns, cluster objects, `MVS_MVF1` | 1.3, 9.1, 10.3 |
| extension: reserved bytes zero | run `u16`, postings `u32`, cluster flags, rerank padding | 3.1, 3.2, 6.2, 7.4 |
| extension: required and ignorable tags | every tag required | 2.2 |
| extension: codec byte and payload encoding | zstd and JSON implied | 6.2 |
| extension: `wide` flags | u16 ids, sub-clusters, field ordinals, keyword value length | 3.4, 6.3, 7.2 |
| extension: BM25 header | tantivy files bare | 8 |
| rule 1: digest algorithm id | implied by magic | 1.4 |

### B.13 Open questions

Things a second implementer would have to guess from this commit:

1. **ChaCha8 stream.** No test vector pins the `rabitq1` signs. Section 4.2
   states the stream as `rand_chacha 0.3.1` and `rand_core 0.6.4` implement
   it, read from their published source; a golden value (for example the
   first 64 signs at `P = 1024`) is needed before anyone relies on it.
2. **Floating-point tolerance.** No rule says how close a third-party
   transform, quantizer or score must be. Sign bits of near-zero components
   and exact ties depend on addition order; the SIMD dot product's order is
   build-specific.
3. **f16 overflow.** A component beyond the f16 range is stored as infinity
   in the rerank row; whether a writer must refuse it is unstated.
4. **Unknown metric codes** read as L2. Is that the rule, or should readers
   refuse?
5. **Duplicate or unsorted tag keys** are accepted (last wins). Is a sorted,
   distinct table required?
6. **`rabitq1pr` status.** Readable, never written on this commit. Is it
   part of 2.0?
7. **`default_nprobe` and the head `frontier`.** The query path uses
   `default_nprobe` only when a caller passes a count without a budget, and
   never reads the head's `frontier`; only fsck refuses a head whose
   frontier differs from the generation's (`v2/segment/fsck.rs:337`). Must
   a reader refuse that mismatch?
8. **`MVS_RRK1` envelope.** The query path reads sections without checking
   the body's magic, version, footer or trailer. Is that conforming for a
   third-party reader?
9. **`region_len` against `list_len`** in `MVS_RRD1`: always equal today.
   Which is authoritative if they differ?
10. **Per-cluster min and max in `MVS_RRN1`**: written, unused. Are the
    empty-cluster sentinels `(+inf, -inf)` normative, and may a reader prune
    clusters by them?
11. **Signed zero and number formatting.** `-0.0` sorts before `+0.0` but
    matches equal. Keyword strings of numbers come from serde_json 1.0.149's
    printer (itoa for integers, `zmij` for floats), so `1.0`, `1e21` and
    similar forms are whatever that crate prints. A third-party writer of
    keyword postings must match it byte for byte, and no vector pins it.
12. **Integer precision.** The payload JSON keeps large integers exact, but
    both `MVS_RRN1` and the scan's `coerce_eq` compare through f64, so two
    distinct integers above 2^53 match each other's equality filter. Is
    that the intended rule?
13. **Payload JSON canonical form.** Keys come out sorted because this build
    of serde_json has no `preserve_order`. No written rule requires it; a
    dependency that enables `preserve_order` would change it.
14. **zstd frame parameters** (checksum flag, window, dictionaries) are
    unspecified; the reader accepts concatenated frames.
15. **Word stems.** `.tokens.` parts depend on `rust-stemmers` 1.2's English
    algorithm and the 127-word list at `filter.rs:2139`; neither is pinned by
    test vectors here.
16. **Which paths get postings** depends on `postings-fields.json` and the
    64-path cap. A reader must treat a missing part as "scan"; whether a
    third-party writer must produce any postings at all is unstated.
17. **Tombstone seqs.** `MVS_RRX1` carries a seq per tombstone and per delta
    row; readers ignore them. Is a tombstone naming a row outside its base
    partition's objects valid?
18. **Sidecar row count.** Nothing checks that a sidecar's `n` equals the
    delta object's row count.
19. **Rerank padding and trailing bytes.** Padding bytes are unchecked, and
    `rabitq1` code sections tolerate trailing bytes while `rabitq1pr` ones
    do not. Should both be exact?
20. **Probe ties.** Clusters with equal probe scores are ordered by an
    unstable selection, so two readers can probe different sets at the
    budget edge.
21. **Run order and `level`.** Id lookup follows `meta.json` order, while
    the scan path re-sorts runs by frontier descending, then `RunRef.level`
    ascending (`v2/read/overlay/runs.rs:88-95`). The two agree only when the
    listed order is that order. The header's level byte is never read.
22. **BM25.** The format is tantivy 0.22's file set and its `default`
    tokenizer; an implementer without tantivy has no specification to read.
23. **Multi-vector dimension.** `MVS_MVF1` stores a dimension per document
    and the field has none, so one field can hold rows a query of any single
    dimension refuses. Should a writer refuse a row whose dimension differs
    from the field's first?
24. **Multi-vector scale.** A fold that changes the field rewrites the whole
    object, and a cold search reads the whole `tok8` section. The range-read
    layout (`MVS_MVH1`, `candidates=plaid`) is the planned path for large
    fields; no generation names it, and its bytes are not yet in this
    document.
25. **MUVERA.** Settled by B.10.7: the encoding's seed and parameters are in
    the field's record, every random choice is a seeded xxh3 bit, and
    `conformance/muvera/vectors.json` pins two implementations to each other.
    Open: whether the range-read layout's `candidates=muvera` tag (B.2.2)
    should name the same encoding.

## Part C. Evolution rules (normative from 2.0)

These rules bind format 2.0 and every later version. They come from section 7.5 of Mixpeek's format plan. After 2.0, no change
may break an existing file or an existing reader.

1. Every object begins with a fixed layout (magic, format major, length) and ends with a digest whose algorithm id is
   stored in the object.
2. A reader checks `required_features` before decoding anything. An unknown required feature MUST fail with a typed
   error naming it. Unknown optional features and unknown JSON fields MUST be ignored.
3. Features are append-only: never removed, renumbered or redefined. A field's default is frozen when it first ships.
4. Every encoding, codec, quantizer, metric, index stage and postings kind is a registered id written in the file,
   never inferred from position. Every enum reserves 0 for unknown.
5. A writer declares an edition (the set of features it may emit) and refuses to write outside it. Mixpeek's server
   writes the stable edition only.
6. Statistics and acceleration structures are separate, separately versioned objects, never inlined into data
   objects.
7. Objects are immutable. A new encoding means a new object and a new generation, never a rewrite in place.
8. The only concurrency primitive is create-if-absent on a numbered object.
9. The conformance suite holds a file that uses a fake future feature, and every reader must refuse it cleanly. CI
   runs a compatibility check on every change to metadata.
10. No major version is planned. A major bump would mean these rules failed.

## Part D. Status against 2.0

| 7.5 item | Where specified | State at `e5b01f58ff4` |
|---|---|---|
| 1 Feature gating (`required_features`, `optional_features`, a chain entry version) | A.3.1, A.3.4, A.6 | Absent |
| 2 Schema in durable data | A.3.3.4 | Absent; the metric comes from compactor config |
| 3 A1 running setsum, A2 newest-first keys | A.2.4, A.5.2 | Landed (`5826f05ff45`, `872e75fe203`) |
| 4 Relative blob keys, escaped namespace id | A.2.2, A.2.3 | Keys absolute; the id is restricted, not escaped |
| 5 Named WAL ops, a rule for unknown flags and kinds | A.3.3 | Positional msgpack; no written rule |
| 6 Quantizer described in the files | B.4 | Rotation depends on `rand` 0.8's ChaCha8; no test vector for `rabitq1` |
| 7 Typed postings and filter semantics | B.7 | f64-only numbers; no `value_type`; no null rule |
| Extension points (root `FORMAT` marker, codec byte per page, encryption slot, `wide` flags, record versions) | A.8, B.12 | Absent |

The corpus, the second reader and the remaining gates are tracked in this repository's README.

## Part E. Open questions

Each part ends with its own list (A.9 and B.13). They are the input to the 2.0 decisions: each one is settled by a
rule in this document or by a test vector in the corpus before 2.0.
