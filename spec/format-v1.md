# .mvs: MVS Snapshot Format (MSF) v1

Specification draft, 2026-08-26, the MVS team. Written after Mixpeek decided on
no new container: the format IS the
object layout MVS already writes. This document names it, pins its shape, and
states the invariants a validator enforces. Everything here is derived from
the shipping code; each section cites its source so drift is checkable.

Status: DRAFT v1. Field tables marked TO PIN need one more pass against the
serializers before this freezes. The `format` identifier `lire_rs_v1` already
ships in every meta.json today, so v1 describes production reality rather
than an aspiration.

## 1. Scope and identity

A `.mvs` dataset is one namespace's complete state in an object-storage
bucket. It is a PREFIX, never a single file: many small objects under a
documented tree, because every serving property MVS sells (ranged reads,
parallel restore, lazy per-partition load, delta snapshots, WAL shipping)
depends on that shape. A tool that understands this spec can read, validate,
copy, and merge a namespace without the shard binary.

Format identity lives in `meta.json` as `"format": "lire_rs_v1"`
(object_store.rs:984). MSF v1 is the layout that identifier already names.
Readers MUST refuse a `format` value they do not recognize.

One physical nuance readers must know: a shard may host many tenant-visible
namespaces inside ONE physical dataset whose namespace id is `default`. The
tenant namespace is then a logical scope within the payloads and the
namespace index, and the physical tree below sits under `default`. Single
tenant-dedicated planes write the tenant namespace id directly.

## 2. The tree

For bucket B, namespace N, shard S (S is `s0`, `s0pc`, and similar):

```
B/mvs/snapshots/N/S/latest/
    meta.json                  snapshot descriptor (JSON)
    shard.bin                  monolithic image (non-serverless mode only)
    payloads.bin               payload store blob (multipart-streamed)
    keyword_indexes.bin        keyword index image
    namespace_index.bin        logical-namespace index
    indexes/
      <index_name>/
        manifest               partition manifest (LIRE_MN envelope)
        partitions/
          000000.bin           partition blob, zero-padded u32 id
          000001.bin           ...
B/mvs/snapshots/N/S/versions/<snapshot_id>/   immutable history, same shape
B/mvs/wal/N/S/
    0000000001.wal             sealed WAL segment, zero-padded seq (10 digits)
    ...                        plus the shipped-highwater marker object
B/mvs/leader/N/S/leader.json   {"pod_identity": str, "promoted_at_epoch": u64}
B/mvs/lineages/N/S/<history_id>.json   lineage record, create-only (§3.7)
B/mvs/artifacts/N/S/sha256/<hex>       content-addressed artifact (§3.8)
B/mvs/serving/N/S/<epoch>-<seq>        serving chain, create-only (§3.9)
```

Component members (the manifests, partition blobs, `payloads.bin`, payload
deltas, `keyword_indexes.bin`, `namespace_index.bin`) may end in a 40-byte
digest footer; §3.10 defines it and every reader rule below applies to the
bytes in front of it.

Sources: snapshot key builders and the layout notes in object_store.rs
(padded `{:06}.bin` partition names at object_store.rs:1386, sealed
`{seq:010}.wal` parsing at wal/mod.rs:1071); leader schema at
object_store.rs:731. The serverless restore path reads namespace index and
centroids first and lazy-loads partitions afterward, which is why every
component is a separate object.

## 3. Objects

### 3.1 meta.json

Written at every snapshot (object_store.rs:975-995; versioned form at 1150).
Base fields:

| field | type | meaning |
|---|---|---|
| namespace_id | str | physical namespace of this tree |
| shard_id | str | shard within the namespace |
| point_count | u64 | points covered by this snapshot |
| snapshot_size | u64 | bytes of the primary image |
| format | str | format identity, `lire_rs_v1` |
| created_at | str | RFC3339 write time |
| snapshot_id | str | versioned snapshots only |

The writer merges an `extra` object into the base; live keys observed in
production include `last_compacted_seq` and `keyword_index_covered_seq`
(compaction and coverage frontiers) and the codebook version stamps the
learned-index lifecycle relies on (VISION.md section 6). TO PIN: enumerate
the full extra-key set from every snapshot call site.

Reader rules: `last_compacted_seq` is the WAL replay floor. A reader MUST
treat missing frontier keys as zero, never as current (the frontier clamp clamp
family).

`durable_confirmed_seq` (optional u64, added by the durability change) is the seq through
which this snapshot is known to hold every WAL entry: the highest seq the
writing process confirmed durable after one of its own snapshot commits,
capped at `last_compacted_seq`. It is never copied from a restored stamp,
and it is omitted, not written as 0, when the writer has confirmed nothing
since it started. A reader MAY start WAL replay above it; it MUST NOT start
above `last_compacted_seq` on its account. Missing or 0 means "not
recorded": the reader replays from its other floors (the retained-floor change retained
segment floor in shard-rs), which is what every snapshot written before the
key existed gets. The key is additive, so older readers ignore it.

**Identity fields carry the DATASET identity** (decided 2026-09-04,
answering the identity audit's third identity question; the §3.9 classification
extended from keys to persisted identity fields). `namespace_id` and
`shard_id` here, and the pair in shard.bin's header (§3.2), self-describe
the tree the artifact is stored under: for a forked lineage that is the
resolved pair, so `shard_id` carries the decorated id (`s0@<history_id>`)
and `namespace_id` stays PLAIN, because the decoration rides on the shard
segment only. (An earlier version of this block also named "the namespace
the manifest is checked against"; the identity audit measured that away: the manifest
carries NO identity, and `serialize_manifest_checked`'s namespace
parameter appears exactly once in the function body, as an error-label,
with "checked" meaning the codebook refusal's codebook refusal. The identity-bearing
artifacts are meta.json and the shard.bin header, and nothing compared
either against the prefix its bytes were fetched from.)

Two consequences worth the sentence each: a reader handed a bare prefix
learns which dataset its bytes belong to from the bytes, which the
portable-validator promise requires, and any check comparing artifact
self-identity to the prefix it sits under agrees by construction instead
of needing a fork special-case forever. The alternative (the logical
pair, "the identity the client asked for") writes a self-description that
disagrees with the artifact's own location and sits latent until
something compares them.

**The fork RE-STAMPS identity, because a verbatim copy violates this rule
at birth** (2026-09-04, from the identity audit's measurement: `fork_generation`
copies artifacts verbatim rewriting only the KEY, so a fork's copied
meta.json and shard.bin header name the SOURCE pair under the destination
prefix from the first instant, with no later bug required). Of the three
ways out, tolerating the source pair weakens the check to nothing, since
a genuine wrong-prefix mistake produces exactly the source pair, and
reading the fields as pair-at-write-time is the logical answer under
another name that additionally makes one prefix self-describe
inconsistently between copied and post-fork artifacts. So the fork
rewrites: identity fields in copied meta.json and the shard.bin header
are re-stamped to the destination pair THROUGH THE ARTIFACT'S OWN
WRITER, with fail-closed refusal on content the writer cannot parse,
leaving an unreferenced prefix. This is not a new discipline: the fork-bounded boot change
already established that a fork is not a verbatim copy where content
self-describes wrongly (the straddling segment is re-sealed through the
writer's own framer, refusing the undecodable), and identity is the
second instance of the same rule. shard.bin's checksum trailer (§3.2) is
recomputed during the copy stream, and its retirement shrinks
this obligation to meta.json alone.

- **I13 self-identity.** meta.json's pair, and shard.bin's header pair
  where present, equal the (namespace, shard) of the prefix the bytes
  were fetched from, checked at restore and by fsck, refusing a mismatch
  in either direction. Strict on purpose: the fork re-stamp is what makes
  strictness compatible with forks, and a tolerance for the source pair
  would bless exactly what a wrong-prefix accident produces. I13 is the
  ONLY enforcement; the write path enforces nothing (noted 2026-09-04
  from the identity audit wiring): `write_snapshot_meta_with_extra` builds the
  KEY and the BODY from the same pair it was handed, so post-fork writes
  self-describe correctly by construction ONLY when the caller resolved,
  and a half-wired caller produces a correctly-keyed artifact whose body
  names the wrong pair. The write path looks self-evidently right when
  read, which is exactly why this sentence exists: correctness there is
  caller-side, and the restore-time and fsck checks are where a
  mis-resolved writer is caught, not the write.

One obligation remains open from the original decision, and the identity audit has
discharged the other: the persisted-`shard_id` reader enumeration is done
(restore paths round-trip it self-consistently; the coordinator's
NamespaceManifest `shard_id` is a ROLE in a different artifact and
untouched by decoration; WAL models follow their already-RESOLVED
family).

### 3.2 shard.bin and the checksum trailer

The monolithic image, written only in non-serverless mode (serverless mode
skips it and restores from components; grpc.rs, "skipping monolithic
shard.bin serialization"). PINNED (shard.rs:128-134): the image opens with
magic `MVS_SNAP`; format version 2 is the with-checksum generation.
Integrity is an INLINE TRAILER of exactly 41 bytes appended to the file:
magic `MVS_CSUM` (8 bytes) + algo byte (1 = SHA-256) + the 32-byte SHA-256
of everything before the trailer. The restore path verifies it and refuses
a mismatch (`restore_rejects_checksum_mismatch`). There is no sidecar
checksum object; `mvs fsck` verifies the trailer directly.

### 3.3 Partition manifest

Binary envelope: magic `LIRE_MN` + zero pad carrying a version byte
(currently 0x01), then `header_len: u32le`, then a JSON header
(lire.rs:5096-5130). PINNED header keys, re-read against the writer at
`lire.rs:6040` on 2026-09-02: `dim`, `metric`, `partition_target`,
`partition_max`, `nprobe`, `staging_flush_threshold`, `total_points`,
`partition_count`, `partition_files`, `pq_m`, `pq_nbits`,
`pq_min_train_samples`, `rabitq`. The last four were missing from this list
before the format review. `partition_files` holds the blob basenames, exactly
`{id:06}.bin`, sorted; the by-name partition declaration made the declaration by-name so a filename-set
diff can catch vanished blobs that a count check passes. The magic is 16
bytes: `LIRE_MN\0` plus seven zero bytes plus a version byte, currently 0x01.
Readers ignore unknown keys; a manifest without `partition_files` is
UNVERIFIABLE, never "declares nothing". A manifest may end in a §3.10 digest
footer, which a reader strips and checks before parsing; the layout above
describes the body in front of it.

OPTIONAL key `provenance` (the build provenance change, added 2026-09-25): the build provenance of
the index, an object with `model_id` (always present when the key is), and
`model_revision`, `task`, `dimension`, `distance`, `feature_uri` when the
writer declared them. It names the embedding model and task that produced the
index's vectors, recorded by the write that created the index. Absent on every
index built before the key existed, and on any index whose writer declared
none; absent means "unrecorded", never "unknown model is fine". The same key
rides the full `LIRE_RS` index header. A copy, fork or repair path carries it
because it carries the manifest.

**The manifest carries no per-partition statistics.** Every key above is
either global configuration or a corpus-wide total. There is no per-partition
point count, no centroid (it lives in the blob body at offset 16), and no
payload-field bounds. A planner reading only the manifest learns which
partitions exist and nothing about what is in them, which is the capability
gap analysed in `an internal design note` §2.3.

**The manifest DOES carry the PQ codebook** (ADDED 2026-09-03; measured by
the MVS team in the namespace copy change amendment a6d2e96aee, after this spec's silence on
codebook location misled that design into "the target inherits it by loading
the blob"): the codebook bytes sit in the manifest immediately after the
JSON header and are parsed back by the manifest reader. The RaBitQ codebook
is stored NOWHERE: it is a seed-deterministic function of `dim`, rebuilt
from the header's `rabitq` flag, and that flag going missing is the a75
dark-index incident. Consequence for every copy, fork, or repair path: a
manifest is a LOAD-BEARING decode artifact, not a listing. Taking the
partition blobs and synthesising a fresh manifest hands the target a PQ
index with no codebook and a dark RaBitQ index, both serving wrong answers
rather than failing. Copies carry the manifest.

### 3.4 Partition blobs

`partitions/{id:06}.bin`. Partition blobs are BINARY with an 8-byte magic
header. PINNED against the writer (`lire.rs:6272` serialize_partition) and
against the independent parser at `grpc.rs:6758`, which walks the same layout
and whose doc comment states it; the two agree.

⚠ CORRECTED 2026-09-02 (the MVS team, the format review). This section previously said
partition blobs are "headerless BINARY" and placed `partition_id` at offset 0,
which shifted every offset by 8, mis-stated the ranged-read prefix length, and
gave the section order with the vectors and deleted set swapped. It carried a
"CORRECTED from the first draft" note, and that earlier correction is the one
that introduced the error: the first draft was wrong that the envelope is JSON
and right that an envelope exists. The `LIRE_RS\0` magic at lire.rs:5441 does
belong to the index image inside shard.bin, and partition blobs have their own.
Anything written from the old table (`mvs fsck`, an external reader) would have
read garbage.

| offset | field | type |
|---|---|---|
| 0 | magic | `LIRE_P\0\x02` (v2), `\x03` (v3), `\x04` (v4) or `\x05` (v5), 8 bytes |
| 8 | partition_id | u32le |
| 12 | dim | u32le |
| 16 | centroid | dim x f32le |
| 16 + dim*4 | n_live | u32le |
| 20 + dim*4 | point ids | n_live x (id_len u16le + id bytes), VARIABLE |

Sections follow in this order, each immediately after the last:

| section | encoding |
|---|---|
| deleted set | count u32le, then count x row-offset u32le |
| raw vectors | `has_vec` u8; if 1, n_live x dim x f32le (v2, v5) or f16le (v3, v4) |
| PQ codes | `has_pq` u8; if 1, pq_m u16le, then n_live x pq_m x u8 |
| RaBitQ (v4 and v5) | flag u8 = 1, len u32le, then `RaBitQCodes::to_bytes` |

The magic is the version discriminator. v2 and v5 carry raw vectors as exact
f32; v3 and v4 carry them as f16, which made a vector read back after an
export and a reload differ from the one written (the f16 reload fix, 2026-10-31). Since
then the shard writes v2 for every partition without RaBitQ codes (v2 was
always accepted by the shard's own readers) and v4 for a RaBitQ partition;
v5 (v4's layout with f32 raw) is readable from the same change and written
from the following roll, so a rolling deploy never meets a magic it cannot
parse. A reader of this format accepts all four.

Ranged-read validation and routing need the first `20 + dim*4` bytes, which
carry the magic, id, dim, centroid, and live count. **Nothing beyond that is
seekable.** The point-id section is variable-length, so reaching any later
section requires walking every id; `partition_blob_has_raw_vectors`
(`grpc.rs:6758`) does exactly that to read one flag byte. A sectioned footer
carrying absolute offsets is the v1.1 candidate that would make single-row
reads possible (the format review §3, item 5).

The `deleted` set is normally empty at rest: compact-on-export compact-on-export drops
dead rows at serialization and writes a zero count, and the export compaction change extended the
same row selection to the RaBitQ section. A compacted blob is a valid v3 blob,
so this needs no reader change. A non-empty deleted set means the blob predates
compaction or was written by a path that skipped it.

Serializer guarantees the spec inherits (load-bearing for validation):
pairing-broken partitions NEVER emit a blob (the pairing skip skip; the prior
durable blob is preserved and restart-heal re-syncs), and a desynced
matrix is dropped or the partition skipped rather than written
(the off-lock split skip, the #296 off-lock-split skip). Consequence: DURABLE blobs are
internally consistent by construction, so bucket-side validation checks
staleness and manifest honesty, while in-memory divergence is the
`mvs_shard_dense_pairing_broken_partitions` gauge's job.

Reader rules: refuse unknown section layouts rather than skip them. Dead
slots are compacted out at export, so a blob's rows can be fewer
than its lifetime appends. A blob may end in a §3.10 digest footer: strip a
RECOGNISED footer first, then apply the trailing-bytes refusal to the body.
Bytes past the last section that are not a recognised footer are still an
unknown layout and still refused.

### 3.5 WAL segments

Sealed segments named `{seq:010}.wal`, parsed by name (wal/mod.rs:1071);
each carries ordered upsert and delete ops from its starting sequence. The
marker object is PINNED: `wal/{ns}/{sid}/highwater.json`
(object_store.rs:1951), recording the highest shipped `to_seq`. The writer
enforces monotonicity on it (the frontier monotonicity rule: a backward write is refused and
counted, never applied), so readers may treat regression as corruption. A
replica or rebooting shard restores the snapshot, then replays shipped
segments from `last_compacted_seq` forward to the highwater.

#### 3.5.1 WAL entry encoding (PINNED 2026-09-03, closing §7 open item 3)

Specified by the MVS team from a proposal and a measurement;
verified against the writer (`frame_entry`, wal/mod.rs:125) before pinning.
Each entry in a segment is framed:

| offset | field | encoding |
|---|---|---|
| 0 | raw_len | u32le; bit 31 is the CRC flag, bit 30 the BATCH flag, low 30 bits the byte length of the body |
| 4 | crc32 | u32le, crc32fast over the body (present when the CRC flag is set; every current writer sets it) |
| 8 | body | MessagePack (`rmp_serde`) of `WalEntry`, or of an array of `WalEntry` when bit 30 is set |

**Batch frames (bit 30, amended with the batch frame change).** A multi-entry append MAY be
written as ONE frame whose body is a MessagePack array of `WalEntry`, each
element in one of the four wire shapes below, covered by the frame's single
CRC. A conforming reader flattens the array in order, so a batch frame reads
as the same entry stream its per-entry frames would. The point is atomicity
under a crash: written as N frames, a batch cut by kill -9 left K complete,
CRC-valid frames and replay applied K of N operations of a write nobody
acknowledged (measured by the H1 harness: 337 of 500). As one frame, the
declared length running past the bytes on disk, or the CRC failing, rejects
the whole batch, and it contributes ZERO entries.

- Bit 30 was part of the length before this amendment and was zero on every
  frame ever written, since no single entry reaches 1 GiB (the shard's gRPC
  limit is 256 MiB), so masking it out changes no existing frame's length.
- A batch flag without the CRC flag is corruption, never a format: every batch
  writer sets both.
- A reader that predates bit 30 reads a batch frame as a length of at least
  1 GiB: a truncation error, or a torn tail at the end of an active segment.
  It never mis-applies the entries and never applies them either.
- READERS-FIRST: writing batch frames is the `batch` value of
  `MVS_WAL_ENTRY_V2_WRITES` (implies v2 entries; `1` alone does NOT write
  batch frames, because the v2 readiness census does not measure the batch
  reader). Flip it only once the readiness census, run with the commit that
  added batch-frame decoding as its required commit, says every serving leg
  and every inspector (msf-read) decodes them.
- A torn tail in the ACTIVE local segment is cut off at recovery, before
  anything appends after it; left in place, the torn frame's declared length
  would swallow the next boot's view of later, acknowledged frames.
- Re-sealing (fork truncation, active-segment rewrite) writes per-entry
  frames. That is selection, not mutation: every entry keeps its seq, op and
  stamp, and a sealed segment's batches were already complete.

`WalEntry` v1, the version every current writer emits:
`{ version: u8 = 1, seq: u64, op: WalOp }` with `WalOp` one of `Upsert`,
`Delete`, `DeleteByFilter`, `UpdatePayload`, `DeletePayloadKeys`.

**Four wire shapes are load-bearing history, not decoration.** The decoder
accepts the versioned map, a legacy map with no version field, and tuple
forms of each; entries predating the version field decode through the
legacy arms. A conforming reader implements all four.

**The supported set is a reader property distinct from the written
version** (`SUPPORTED_WAL_ENTRY_VERSIONS`, wal/mod.rs:57, with a gate that
reds if v1 leaves it). Dropping a version from the set is a RETENTION
decision: it renders retained history in that version unreplayable, and it
goes through the same review as shortening a retention window. The version
check is membership in the set, never equality with what this build writes
(15f224a89d: equality made a bump silently unable to replay its own
history, and a 1202-test suite did not notice).

**v2 is defined here in full so the format moves once.** v2 adds
`occurred_at: Option<u64>` (unix milliseconds) AND licenses the
control-plane `WalOp` vocabulary: `CreateIndex`, `DropIndex`,
`SetIndexConfig`, `SetCodebook`, `SetQuantizationPolicy`. A `WalOp` is
externally tagged and `rmp_serde` writes the variant NAME, not an index
(measured: `81 a6 "Delete" ...`), so appending, reordering and removing an
unused variant are wire-safe while RENAMING one is a breaking change. A
reader whose vocabulary lacks a variant does not skip the field, it fails
to decode the entry, so "the reader is complete" is a precondition and not
a nicety. A v2 READER must
accept the full v2 vocabulary from day one, readers-first like every
migration in this document; writers may emit any subset, so the
`occurred_at` writer and the control-op writer can land in either order
under the one bump with no window where a mixed fleet meets an unknown
version.

**Readers-first creates a testing blind spot, and fixtures at the NEW
version are the only instrument inside it** (added 2026-09-04, measured on
the second decoder). A reader test driven by the current writer cannot
exercise the reader's newer arms: while the write gate is off, every
`occurred_at` is None, so a reader sorting by `occurred_at` instead of
`seq` PASSED the real-writer round-trip, every key collapsing to zero
under a stable sort. The defect is armed by the DEPLOY that flips the
write gate, not by any code change, and no test against the real writer's
output could catch it beforehand. Since readers-first means the reader
ships ahead of the writer by design, the whole window between the two is
exercised only by synthetic new-version fixtures, and that window is
exactly when the new arms are least reviewed. So: fixtures at the new
version, including adversarial orderings (an `occurred_at` that DESCENDS
while seq ascends), are not a weaker substitute for pinning against the
real writer, they are the only instrument that reaches the new arms at
all, and the natural reading of "pin it against the real writer" argues
against writing exactly the tests this paragraph requires.

**THE WIRE SHAPE FOLLOWS THE VERSION FIELD** (added with the v2 reader, the v2 reader change).
`frame_entry` serializes with `rmp_serde::to_vec`, the compact form, so an entry
reaches the disk as a positional ARRAY and the version decides its arity: v1 is
`[version, seq, op]` and v2 is `[version, seq, occurred_at, op]`. A v1 reader's
wire arm is a 3-tuple, so it does not ignore a v2 entry's extra field, it FAILS
TO DECODE THE ENTRY. Two consequences a conforming implementation must carry:

- A derived struct serializer counts fields and knows nothing about versions, so
  it would emit four elements for a v1 entry too. The encoder must dispatch on
  the version, and must REFUSE a v1 entry that holds an `occurred_at` rather
  than truncating it away.
- Readers-first is not advisory here, it is the difference between a replica
  replaying and a replica refusing. `MVS_WAL_ENTRY_V2_WRITES` gates v2 WRITES
  and is off by default; `SUPPORTED_WAL_ENTRY_VERSIONS` carries `2` from the day
  the reader ships. The gate flips once a census of running binaries says every
  serving leg decodes v2 (`infra/gke/scripts/mvs_generation_readiness_census.py`
  answers that question for any required commit). Measured on the day the reader
  landed: 7 of 9 running shard legs were on builds that predated it.

**An entry with no version field decodes as v1, never as what this build
writes.** The pre-bump decoder labelled it with the current write version, which
was indistinguishable from correct while that version was 1 and became a lie at
the bump: a versionless entry cannot carry `occurred_at` or a control op, so
labelling it v2 claims a vocabulary it does not have, and routing it through the
v2 constructor would have given it a decode-time stamp recording when the
segment was replayed.

The guarantee frontier is an object of this format:
`history/guarantees.json`, a sibling of `retention_policy.json` under the shard
prefix, schema version 1, carrying `exact_history_from_seq`,
`exact_timestamp_history_from_seq` and `full_control_history_from_seq`. Each is
OPTIONAL and absence means "no frontier recorded", which a reader must degrade
to legacy-approximate rather than treat as zero. A frontier of `0` is REFUSED on
parse: `Wal::append` assigns `seq + 1`, so seq 0 is never a real entry, and a
zero can only be an absent value serialized as a number. It reads as "exact from
the beginning of time", which promises exactness over precisely the history that
does not have it. The frontier is written ONCE per guarantee; moving it forward
on a later boot erases the exactness of everything between the two values and
leaves an object that stays well-formed and self-consistent with the wrong
number.

`occurred_at` semantics (owned by Mixpeek's point-in-time recovery design (internal)
§4.3, stated here because the field is format):

- Stamped at ASSIGN time: the instant the writer assigns `seq`, from the
  writer's clock. Not seal time and not ship time, which collapse to
  segment-cadence resolution and are exactly the legacy staircase this
  field replaces.
- `None` means "predates the field", never "at the epoch". The two facts
  stay distinguishable by construction.
- Stamped ONCE and immutable, and the preservation is PER-ENTRY (clarified
  2026-09-04 with the fork-bounded boot change): every path that moves entry bytes (segment
  ship, namespace copy, fork, lineage copy) preserves each entry it
  carries; a path that re-stamps on re-write corrupts observation
  history. A fork's truncating re-seal EXCLUDES entries above the fork
  target, which is selection, not mutation: the entries it keeps carry
  their original stamps, and the segment being byte-different from its
  source is correct. What per-entry preservation protects is MEANING, not
  bytes (measured 2026-09-04, the fork-bounded boot change's normalisation test): a re-seal may
  normalise a pre-version-field entry to an explicit v1 frame, two-element
  becoming three-element, with the same seq, the same op, v1 semantics
  either way, and no stamp acquired. The two readings coincide for every
  entry a current writer produced and diverge only for versionless legacy
  entries on a forked old prefix; preserving the legacy shape was
  rejected because it would put remember-how-I-was-decoded state on the
  hot entry struct for that corner alone. `seq` remains the only
  ordering; a clock step can make `occurred_at` locally non-monotonic and
  that is stated behavior.

Pinning this encoding is also what upgrades invariant I5 from endpoint
checks to real abutment: a segment name carries only its `from_seq`, so
interior gaps were unmeasurable from names alone; a validator that decodes
the last entry of a segment reads its true `to_seq` and can check that
consecutive segments abut. That validator upgrade lives with the I5 health
work, not with this pin.

**The to_seq mechanism: name-encoded sidecar plus a one-time decode
backfill.** SUPERSEDES, same day, the decode-in-msf-read decision this
block carried for a few hours on 2026-09-04 (decided by the MVS team,
adopting one proposed mechanism and one proposed synthesis after the two
decisions collided on the consumer; the earlier block was right that the
shipped backlog is the population a window health check must see, and
wrong to put the permanent cost of that ONE-TIME need into the minimal
reader as two dependencies and watermark state).

- **The sidecar**: `wal/<ns>/<shard>/<from:010>.<to:010>.abut`, ZERO
  bytes, create-only, written at seal beside its segment. The fact lives
  in the KEY, so abutment is PURE LISTING off the listing msf-read already
  does: no stat, no download, no decode, no new dependency. It is also
  immune to metadata-surface churn by construction, which is not
  hypothetical: the 0.58 opendal bump removed Metakey (f0e47c0bf0) and
  GCS's lister surfaces no user_metadata, which silently invalidated the
  listing-via-metadata option some earlier analysis assumed.
- **The backfill**: a ONE-TIME shard-rs audit (shard-rs already carries
  rmp_serde and crc32fast, so no second WAL decoder is born and §7 item
  3's second-decoder amendment stays unexercised) decodes each
  pre-sidecar segment once and WRITES ITS SIDECAR. On completion it
  writes `wal/<ns>/<shard>/abutment.ready`, create-only. The backlog is
  measured exactly once, and the format converges to ONE regime: every
  segment has a sidecar, forever.
- **I5 semantics across the transition**: before `abutment.ready`,
  un-sidecared segments report UNMEASURED pending backfill, never a
  finding. After it, a listed segment with no sidecar IS a finding, fail
  closed, and the heal is a one-segment decode in shard-rs writing the
  missing sidecar (the crash window between a segment PUT and its sidecar
  PUT makes this reachable in normal operation).
- **The trust boundary, stated rather than implied, in two halves**
  (write half tightened 2026-09-04 by the abutment sidecar change implementation). At WRITE
  time the claim is anchored in bytes by construction: the sidecar writer
  derives `to_seq` from the segment bytes it just PUT
  (`wal::segment_to_seq(data)`), never from a caller-passed value, so
  name and content agree at the moment of writing and a wrong sidecar
  requires a decoder bug rather than a caller's arithmetic. This is also
  what keeps "every path that writes a sealed segment writes its sidecar"
  true as paths get ADDED rather than true-until-someone-forgets: no call
  site carries to_seq knowledge to get wrong, and the fork-bounded boot change creating the
  second writer path within a day of the first is the evidence that the
  paths do get added. The backfill inherits the property for free, since
  it decodes each segment to write the sidecar. At READ time the claim is
  still a NAME: nothing re-verifies it later, a segment replaced or
  rotted under its sidecar still asserts, and listing-based I5 verifies
  the CONSISTENCY of claims rather than their truth. A suspected-wrong
  sidecar is settled by the shard-rs decode tool. And a read-time
  byte-verification, if it is ever wanted, is that same shard-rs decode
  tool run ON DEMAND, never a change to the listing path: the pressure to
  answer "should I5 verify the bytes" by putting a decoder back into
  msf-read is exactly what the zero-dependency reader forecloses, and the
  answer is a separate tool, not a listing-path change. The read-time half
  is the price of the zero-dependency reader, and it is accepted knowingly.
- **Object user metadata remains RULED OUT as a carrier for format
  facts**, unchanged from the superseded block and reinforced by the
  Metakey removal above: write-side support diverges by backend through
  opendal (the sequenced commit chain capability minefield), and metadata silently
  vanishes under a naive download-and-upload copy. Facts live in object
  BYTES or in create-only sibling objects; here, in the sibling's name.
- **The deciding constraint, made explicit at the MVS team's request so the
  trade is chosen rather than silent**: fsck in msf-read IS the
  anti-lock-in artifact (the format review §2.11: build the reader or soften the
  claim), so I5's interior must be checkable by the STANDALONE reader
  against a bare prefix. Only the name-sidecar gives that.
  Decode-located-in-shard-rs (the MVS team's alternative synthesis, which
  would equally have kept msf-read dependency-free) keeps total coverage
  but splits I5's interior behind the core build forever, weakening the
  portable-validator promise. Decode therefore survives in exactly the
  two transient places shard-rs already owns, the backfill and the heal,
  and the standing mechanism carries no watermark at all, which also
  retires the silent-blindness class an over-advancing watermark invites.
- **Two integration rules, named by the MVS team so they are rules and not
  discoveries**: the fork WAL-copy carries segments, their
  `.abut` sidecars, and `abutment.ready` as ONE population, so a fork
  never re-enters the pre-backfill state; and the janitor deletes a
  segment's sidecar in the same pass as the segment. A sidecar surviving
  its segment asserts abutment for history that no longer exists, and
  listing-based I5 reports that inverse orphan as a finding.
- **Every path that writes a sealed segment writes its sidecar in the
  same act** (added 2026-09-04 with the fork-bounded boot change, which created the second such
  path). The ordinary sealer is not the only writer any more: a fork
  TRUNCATING-RE-SEALS the straddling segment at the fork target through
  the writer's own framer (via `put`, not `Wal::seal_current`), because a
  whole-segment copy carries entries above the target and the serving
  boot replays unbounded by design, which is a quiet PITR correctness
  failure with every checksum green (an internal design note).
  Consequences this block owns: the re-sealed segment's sidecar carries
  the FORK TARGET as its `to`, its name keeps the source's `from_seq`
  while its content legitimately ends early, so BYTE-COMPARING a fork to
  its source is not an integrity check and never was one; and the
  one-time backfill enumerates FORKED prefixes too, which are ordinary
  `wal/` trees under a decorated shard id. A rewrite path that forgets
  its sidecar recreates the un-sidecared population silently, which after
  `abutment.ready` pages as a finding, so the rule is load-bearing, not
  hygiene.

### 3.6 leader.json

`{"pod_identity", "promoted_at_epoch"}` (object_store.rs:731). This is a
HEARTBEAT, refreshed by the writer's flush loop for every loaded namespace;
`promoted_at_epoch` advances on every renewal, so a single read carries no
promotion history. Staleness beyond `MVS_LEADER_TTL_SECS` (default 300)
means no live leader. Incident procedure for the split-brain discriminator
(two spaced reads) is in docs/HA_RUNBOOK.md as corrected in 486ccc5522.

### 3.7 Lineage records

ADDED 2026-09-03 (specified by the MVS team,
routed through the MVS team; shape proposed by the MVS team). Motivation: a WAL
`history_id` changes when history renumbers (a rewind-restore or a PITR
fork), `owner.json` holds ONE lineage at a time, and the landed
`parent_history_id` edge (b562fdb23f) survives only until the next mint. So
after A forks to B forks to C, nothing durable says what A was, and a
crash-loop that mints repeatedly orphans exactly the consumers most likely
to be holding an old position.

One record per lineage, written CREATE-ONLY at replay completion (the same
mint moment that decides `history_id`), never overwritten:

    lineages/<ns>/<shard>/<history_id>.json
    { "parent_history_id": str | null,     null for a first lineage
      "fork_seq": u64,                     seq in the parent the mint rewound
                                           to or forked from; 0 when null
      "minted_at": str,                    RFC3339
      "boot_id": str }                     the minting boot

Rules the primitive gives for free, stated so nobody rebuilds them: two
boots racing a mint collide on the object name and exactly one wins, which
is contested-mint detection; and immutability means a record can be trusted
as the mint-time fact even after the minting pod is gone.

Retention: FOREVER, scoped to the namespace (deleted only when the
namespace is deleted). Records are tiny, mints are rare, and a lineage
record is the only thing that makes a held position from an expired history
resolvable, so it is exempt from generation and WAL retention on purpose.

- **I11 lineage closure.** Every `history_id` observable anywhere in the
  dataset (owner.json, a lineage record's `parent_history_id`, any
  generation or commit-chain reference) has a lineage record, and the
  parent relation is closed: following `parent_history_id` from any record
  reaches records all the way to a null parent. A missing record is a
  finding; a parent chain that dangles is the orphaning this section
  exists to prevent.

### 3.8 Content-addressed artifacts

ADDED 2026-09-03 (specified by the MVS team, resolving §7 item 4b; the
consumer that was refusing on its absence is I10's reachability walk,
fca47381f1, whose incomplete-graph refusal becomes real protection the
moment this section gives it a key to build). This is also the concrete
layout for §4b's first bullet: "compute artifacts as format citizens" now
has its object naming.

An artifact referenced by content hash from a control op (`SetCodebook`'s
`codebook_hash` today; anything later that follows the same rule) is one
object:

    B/mvs/artifacts/N/S/sha256/<hex>

- `<hex>` is the lowercase hex sha256 of the object's EXACT bytes. There is
  no envelope: the bytes are the artifact, so verification is
  `sha256(object) == key == reference`, one rule for fsck, the sweep, and
  the applier alike.
- A bare 64-hex reference in an op means sha256. The form `<algo>:<hex>` is
  reserved so a future algorithm is additive (a new path segment beside
  `sha256/`), never a reinterpretation of existing references.
- References are LOWERCASE-ONLY (clause added 2026-09-03 after the first
  consumer, d912e8cf1c, refused rather than guessing the case rule, which
  was correct). Uppercase or mixed-case hex is MALFORMED, exactly like
  wrong-length hex: unplaceable, routed to the incomplete-graph refusal,
  never normalised and never accepted as a distinct key. Writers MUST emit
  lowercase. Rationale: one artifact has one key and one spelling.
  Normalisation in consumers is a bug class that re-arms in every new
  reader, and the reader that forgets it mints a second key for the same
  bytes, at which point a sweep deletes the copy nobody is holding.
- CREATE-ONLY, and here create-only is also idempotent by construction:
  the key is a function of the content, so a refused PUT on an existing key
  means the bytes are already there. Two writers racing the same artifact
  both succeed in effect.
- Scoped per `N/S` on purpose, like snapshots, wal, and lineages.
  Content-addressing would permit bucket-global dedupe, and it is forgone:
  a shared artifact would need cross-dataset reference counting before any
  GC decision, which is the coupling this tree has avoided everywhere else.
  A codebook shared by two namespaces is stored twice, and that is the
  cheaper problem.
- Retention is REACHABILITY ONLY (invariant I10, specified in
  Mixpeek's point-in-time recovery design (internal) §5): an artifact lives while any
  retained generation stamp or any WAL control ref in retained history
  reaches its hash, and is garbage when none does. It sits under neither
  the generation schedule nor the WAL window directly.

Where control-op STATE lives, so the storage half of that question stops
looking open: the artifact store holds only referenced BYTES. The durable
home of applied control state is unchanged and already format: codebook
version stamps in meta.json extras (§3.1, the I9 target), index and
quantization config in the manifest header (§3.3). Applying `SetCodebook`
fetches the artifact by this section's rule, activates it, and the next
export stamps it where §3.1 already looks. The shard-side API shape for
holding that state in memory is implementation, not format, and stays with
the implementer.

### 3.9 Serving chain (the promotion pointer)

ADDED 2026-09-03 (specified by the MVS team, resolving §7 item 4 by the
split described at the end of this section; the consumer is the serving chain change,
promotion, which verified the two facts this section exists to fix). Today
a namespace resolves to its prefix BY NAME: `snapshots/{ns}/{shard}` is a
naming convention, not an indirection, so there is nothing to flip. And a
conditional OVERWRITE remains unavailable on GCS through opendal (if_match
is s3-only at 0.58.2, asserted in-shard with s3 as the positive control),
so whatever carries the pointer cannot be a mutable object. Both
constraints are already solved by the §3.5.1-adjacent pattern the sequenced commit chain built
for the COMMIT: a sequenced create-only chain with the epoch in the name.

    B/mvs/serving/N/S/{epoch:020}-{seq:010}

One object per promotion, CREATE-ONLY, never overwritten. Zero-padded
decimal in the name so lexicographic order IS numeric order and the head is
derivable from a LIST alone. Entry body:

    { "prefix": str,          the physical prefix that serves, canonical form
      "history_id": str,      the lineage served there (I11 ties it back)
      "promoted_at": str,     RFC3339
      "boot_id": str }

- **Resolution.** The head is the entry with the highest (epoch, seq). An
  ABSENT chain means name-identity resolution exactly as today, so readers
  ship first and nothing changes until the first promote (the same
  readers-first migration every section of this document uses).
- **Fencing** inherits the sequenced commit chain's analysis wholesale: the epoch is the epoch change's
  `owner.json` generation, a strictly older writer is fenced from day one,
  and a same-epoch race is the residual until the conditional claim change's conditional claim
  makes the epoch unique.
- **Reversible by construction.** Promote-back is a NEW head entry naming
  the prior prefix, never a restore. The chain retains every prior value,
  is the audit trail of promotions, and its entries are retained forever
  (tiny, rare, and history).
- **The root-set rule, and which half of it is live when** (threat model
  measured 2026-09-04, the epoch measurement; the rule is unchanged, its framing was
  inverted for v1). The reachability root set (I10) is enumerated FROM
  THIS CHAIN, not from prefix listing alone: it includes the head's
  prefix AND every prefix referenced by any chain entry within the
  `lineage_retention` window; after the window, the entry remains
  (history) while its prefix becomes collectable. The rule has a
  PROTECTION half (a root is never swept) and a COLLECTION half (the
  chain is what makes a deposed prefix findable at all), and they go
  live at different times:
  - In v1, protection is STRUCTURAL, not rule-borne: `sweepable_keys`
    lists only the shard's own `latest/` and `gen/`, and the fork change forks
    are physical copies sharing no blob, so no sweep can reach another
    prefix's objects. The live v1 half is COLLECTION, and its absence
    fails the other way: after a promote nothing else enumerates the
    deposed prefix, so without chain enumeration it is never collected
    and leaks past `lineage_retention` forever, a cost problem wearing
    a safety costume. A fail-closed refusal until enumeration exists is
    correct and costs nothing before the first promote.
  - The PROTECTION half becomes load-bearing at zero-copy fork
    (COMMIT references across lineages), where shared blobs make
    cross-prefix reachability a correctness requirement rather than an
    enumeration nicety. Build the union there, not before.
- **Fork placement, PINNED rather than opaque** (amended 2026-09-04,
  answering the identity audit's load-bearing-or-aspirational question; the original
  2026-09-03 wording said the chain treats `prefix` as opaque so the
  convention could evolve without touching resolution, and that opacity
  was ASPIRATIONAL insurance whose question the identity audit's enumeration has now
  answered). The prefix is the canonical form `snapshots/N/S/` or
  `snapshots/N/S@<history_id>/`, and a consumer MAY parse it into its
  (namespace, shard) pair, with one obligation: LOUD REFUSAL of any
  prefix off the canonical form, never a guess. Why opacity is not
  load-bearing: the fork WRITER already addresses the decorated pair
  (`fork_generation`), so changing the placement is a format migration
  touching the writer, the janitor, the backfill enumeration and the
  census scoping regardless of how resolution consumes the field; an
  opacity rule honored only on the read side while the write side pins
  the form was spec-code disagreement waiting to be noticed. The entry
  keeps the FULL prefix string rather than a (ns, shard) pair so a
  future placement change arrives as new canonical forms behind that
  migration, met by the refusal rather than by silent misparse. This is
  the document's native idiom, pin the form and refuse the unknown, and
  it licenses the boot-time parse seam over the 23-site signature change.
  An earlier version of this sentence called the two seams "otherwise
  equivalent"; the identity audit's caller-side measurement corrected that (2026-09-04)
  in the parse seam's favour: the resolved pair is the dataset identity
  for every DATASET prefix family, so it redirects `wal/`, `lineages/`
  and `artifacts/` along with the snapshots, while a prefix-only override
  (`served_at`) would have left the non-snapshot dataset families
  pointing at the deposed identity and needed a second mechanism to fix
  it. (This sentence briefly listed `serving/` and `leader/` among the
  redirected families; the classification below is what corrected it,
  and the contradiction lived in this section for under a day.) The
  general fact, stated once so the next prefix-only proposal meets it: a
  forked lineage's decorated pair `(N, S@<history_id>)` IS its identity
  across every DATASET prefix family. (An earlier version of this
  sentence said "every prefix family", which overclaimed; the
  classification below, added 2026-09-04 from the identity audit's wiring
  enumeration, is what corrects it.)
- **Which keys resolve, classified by what they DESCRIBE, so a new key
  family is classified rather than copied from whichever neighbour is
  nearest in the tree.** A key is RESOLVED through the serving pair when
  it describes the DATASET: snapshots, wal, lineages, artifacts. A key is
  LOGICAL, always addressed at the undecorated pair, when it describes
  the shard's ROLE or the resolution ITSELF. The same rule extends beyond
  keys to persisted IDENTITY FIELDS (2026-09-04, the identity audit's third identity
  question): a field that self-describes a dataset artifact carries the
  resolved pair, decided concretely for meta.json and the manifest in
  §3.1. Two key-family members, each with the failure its
  misclassification produces:
  - `serving/N/S` is LOGICAL on BOTH sides, read and write (sharpened
    2026-09-04 after a conflation below nearly taught the opposite). The
    READ trap: resolution reads this chain to compute the pair, so
    resolving it first is self-referential, and a promoted shard looks
    for its chain at the resolved identity, finds nothing, falls back to
    name identity, and serves the deposed dataset forever, with every
    boot agreeing and nothing erroring. The WRITE trap is the mirror: a
    promote written at the decorated pair lands under
    `serving/N/S@hist`, resolution reads `serving/N/S`, finds nothing,
    and the promote is a no-op that returned Promoted. Both are the same
    silent-stable-wrong shape from opposite directions, and the second
    would be introduced by someone making the sides symmetric. The
    decoration appears in exactly one place: the entry's `prefix` FIELD,
    as data. `promote_serving_prefix` and `resolve_serving_pair` both
    take the logical pair, and the test pins it.
  - Do not confuse the serving chain with the COMMIT chain, which is why
    the conflation was possible: `publish_chain_entry` writes
    `snapshots/N/S/commits/{epoch:020}-{seq:020}`, a snapshots-family
    key, resolved like the rest and unremarkable; the serving chain is
    `serving/N/S/{epoch:020}-{seq:010}`. Two chains, two families, two
    paddings, because a commit seq is a WAL capture frontier and a
    serving seq is a promotion counter.
  - `leader/N/S` MUST NOT be resolved, as a SAFETY property: the lock
    says which POD is primary for the logical shard, not which dataset
    is live. Redirected, a promote moves the lock to a new key and a pod
    holding the old one coexists with a pod taking the new one, both
    believing they are primary.
  The corroborating evidence predates the question: `fork_generation`
  writes seven key families at the decorated pair (snapshot objects, WAL
  segments, sidecars, abutment.ready, the highwater, owner.json, and the
  COMMIT chain entry, a snapshots-family key) and touches NEITHER
  `leader/` nor the serving chain (measured: zero references to
  `publish_serving_entry`, `serving_entry_key` or `serving_chain_prefix`
  in its whole body). The fork's authors already treated both logical
  families as belonging to the logical shard before anyone asked the
  classification question.
- **The tiebreaker, and the key that forced it** (added 2026-09-04,
  the identity audit's owner.json question): when a key's FAMILY and its SEMANTICS
  point opposite ways, SEMANTICS wins. `wal/{ns}/{sid}/owner.json` sits
  in a resolved family and carries a writer CLAIM, which is a role, so it
  is LOGICAL: one claim covers every generation of the shard, and a
  promotion does not disturb who may write. Two structural facts decide
  it beyond the semantic rule: the claim's `generation` is the epoch the
  serving chain orders by, so a resolved owner would restart the epoch
  counter at every promotion and break the chain's own (epoch, seq)
  ordering, and `promote_serving_prefix` reads the owner epoch to fence,
  so a resolved owner puts the fence source DOWNSTREAM of the transition
  it fences. All owner.json call sites agree on the logical pair, and the
  agreement itself is pinned, because a mixture (claimed at one key,
  asserted at another) is a fencing mechanism reporting on the wrong key,
  and fencing is what stands between two primaries and one WAL. One
  known tension named rather than hidden: owner.json also carries the
  lineage working fields (`history_id`, `parent_history_id`), which are
  dataset facts, and the fork seeds a decorated copy for exactly that
  half; the durable home of lineage facts is §3.7's records, and the
  claim fields are authoritative ONLY at the logical key. The file
  conflates a role and a bookmark, the same one-tree-apart shape as the
  commit/serving chain conflation, and the authority split above is how
  the spec keeps the conflation harmless until someone splits the file.
- **Resolution sits ABOVE every cache** (added 2026-09-04 from a measured
  incident, not a hypothetical): the NVMe partition cache was consulted
  before resolving, keyed by the logical pair, and a promoted shard
  served pre-promotion partitions from cache indefinitely with both legs
  logging ok. Any cache keyed by shard identity keys by the RESOLVED
  pair or the full object key, never the logical pair, because a
  logical-keyed cache below resolution is the read-side trap of this
  section rebuilt one layer down, silent, stable, and wrong. Applying the
  rule found FOUR instances, not one (2026-09-04, the identity audit sweep), and the
  three beyond the NVMe cache share the signature worth knowing during an
  incident: a logical-keyed cache does not degrade quietly, it
  MANUFACTURES A CONFIDENT WRONG DIAGNOSIS ABOUT SOMEONE ELSE'S SYSTEM. A
  stale retained-floor reports retained seqs as TRUNCATED and consumers
  re-anchor; a floor-observed marker turns a legitimate ABSENT into
  UNREADABLE, freezes WAL GC for the boot, and logs a broken-credential
  diagnosis; a stale generation set fires GENERATION_VANISHED_TOTAL at
  ERROR claiming an external deleter inside the retention window. An
  operator chasing any of the three lands on GCS auth, a bucket lifecycle
  rule, or a competing janitor, none of which is where the bug is. The
  enforcement shape that survives being tired: identity-keyed caches key
  on a ResolvedShard newtype, or carry in place the reason their subject
  is the shard's ROLE.
- **A key two sites must agree on is derived at ONE site and flowed to
  the other** (added 2026-09-04 from a measured half-wiring). The flush
  loop built the payload chain's delta key from the logical pair while
  the writer resolved: before the fix the two derivations agreed and were
  wrong TOGETHER, a self-consistent wrong state, and fixing the writer
  alone made them disagree, producing a chain entry that names a key
  which does not exist, surfacing at restore. So wiring one half of a
  key-producing pair is WORSE than wiring neither, and the migration
  discipline is to resolve both ends in the same change. The structural
  end state is stronger than the discipline: two independent derivations
  of one key IS the defect class, whichever pair of answers they give, so
  the producer derives the key once and the consumer records what the
  producer wrote, the same derive-at-the-source rule the abutment sidecar
  uses for to_seq, applied to keys. Implemented as the destination in
  d19871b1fd, which taught the rule two refinements (2026-09-04):
  - **Two admissible shapes, discriminated by a property of the CALLER,
    not by preference**: whether it can name the key before the bytes
    exist. A caller that can lets the WRITER derive and records the
    returned key (the RPC handler's shape). A caller that cannot (the
    flush loop names the chain entry at export while the write happens in
    a retry loop far later) derives FIRST, and the writer writes where
    told and resolves NOTHING, because resolving again would BE the
    second derivation. Both shapes have one derivation site; picking one
    shape for all callers is the mistake the discriminator prevents.
  - **Closing the divergence door opens the absence door, so close
    both.** Centralizing a derivation converts the derived value into
    CARRIED DATA, and carried data can be absent where independent
    derivation never was. Measured: bytes present with no key fell
    through a widened match to a silent None, no segment written while
    the chain entry already named one, the same
    chain-points-at-an-object-never-written outcome arriving from
    absence rather than divergence. This is a CLASS this document
    already fights in two places without naming it (a member whose
    coverage the cycle did not record is stamped at version, NEVER
    omitted, §the manifest declaration rule; a manifest without `partition_files` is
    UNVERIFIABLE, never "declares nothing", §3.3), so named once: the
    presence of a carried required fact is as required as the payload it
    accompanies, made unrepresentable by the type where possible and
    refused where not, never defaulted through.
- **The fork is the ONE site where both pairs appear, and the blanket
  rule is wrong there** (added 2026-09-04 from 2513115803, verified in
  the committed bytes): `fork_generation`'s SOURCE is a live dataset and
  MUST resolve, or a promoted shard's fork copies the deposed generation
  and reports success, the silent-stable-wrong shape yet again; its
  DESTINATION does not exist yet and has no chain, so every destination
  key keeps the caller's literal pair. "The source resolves, the
  destination does not" is the whole rule, and a blanket resolve of both
  would have been as wrong as resolving neither.
- **A walker proves its own termination state** (added 2026-09-04 from
  the same commit, and it generalises to every check in this document
  that partitions input into counted and excluded regions). The sweep
  guard's brace counter counted `{` inside format strings and doc
  comments, drifted, and classified 1,093 lines of production code as
  test, `fork_generation` in the shadow, which is how a ZERO was reported
  over a count of ONE and a wired flag flipped on it. The direction is
  the danger: a nesting-mistracking walker only ever swallows MORE input
  into the excluded region, so it UNDER-reports, and an under-reporting
  detector's output is indistinguishable from success; a
  found-enough-functions self-check cannot catch it, because a walker
  swallowing a third of a file still finds plenty. The two-line check
  that catches the class: a well-formed input balances, so the walk MUST
  end at depth zero with no string, comment, or frame left open, and
  ending anywhere else is an instrument failure, never a clean result.
  For this document's own readers the same rule reads: a frame walker
  ends exactly at the segment's byte length with no partial frame, and
  early or past is a finding about the WALKER before it is a finding
  about the segment.
- **I12 serving integrity.** The head entry's `prefix` exists and resolves
  to a valid generation (COMMIT present once the gen/ metadata move is primary), and its
  `history_id` has a lineage record (§3.7). A head pointing at a missing
  or invalid prefix is a finding of the worst class: the namespace serves
  nothing.

The §7 item 4 split, so the original question closes honestly: that item
asked about TENANT multiplexing, which logical namespaces live inside a
physical `default` dataset. That membership stays in the namespace index
blob, deliberately, because it is data that versions WITH the snapshot (a
restore of an old generation must restore the membership of that moment).
The serving chain answers a different question, which physical prefix
serves a (physical namespace, shard), and that one needs to be outside the
snapshot because it is what chooses BETWEEN snapshots. One item, two maps,
one resolved as first-class and one resolved as deliberately implicit.

### 3.10 Member digest footer

Added 2026-09-25. `shard.bin` carries its own trailer (§3.2) and a generation
COMMIT carries a set checksum over member NAMES and coverage seqs, but
neither covers the bytes of the members a serverless restore reads. The
footer does: each component member can carry an xxh3-64 digest of its own
bytes, written in the export stream and checked on read.

Members that carry it when the writer's switch is `on` (it is not by
default, see the writer switch below): every dense manifest
(`indexes/<name>/manifest.bin`, including its the manifest history change history copies, which
are copied verbatim), every partition blob, `payloads.bin`, every payload
delta, `keyword_indexes.bin`, and `namespace_index.bin`. `meta.json` does not
(it is JSON and a trailer would break every JSON reader), `shard.bin` keeps
§3.2, and WAL segments are out of scope.

Layout, appended after the member's last byte, all little-endian:

| offset | len | field | value |
|---|---|---|---|
| 0 | 4 | skippable-frame magic | `0x184D2A5D` (bytes `5D 2A 4D 18`) |
| 4 | 4 | frame content size, u32 | `32` |
| 8 | 8 | tag | `MVS_DGST` |
| 16 | 1 | footer version | `1` |
| 17 | 1 | algorithm | `1` = xxh3-64, seed 0 |
| 18 | 6 | reserved | zero |
| 24 | 8 | `body_len`, u64 | bytes in front of the footer |
| 32 | 8 | digest, u64 | xxh3-64 of those `body_len` bytes |

The digest covers the STORED bytes, after any zstd compression or the payload codec change
entry-count framing, so it is checked before anything decodes the member.
A shared test anchor pins the algorithm by value: xxh3-64 of the ASCII bytes
`msf-member-digest-anchor` is `0x716c44c2b492a6a4`.

Recognition: a member has a footer only when its last 40 bytes carry the
magic, the frame size 32, the tag, AND a `body_len` equal to the member's
length minus 40. Anything else is a member without a footer.

Reader rules:

- **Present and verifies**: read the body.
- **Present and does not verify**: REFUSE the member, naming it. The shard's
  serverless restore fails the boot (a damaged manifest, namespace index or
  keyword blob), a partition load fails, and a payload hydration answers
  `DATA_LOSS` rather than "retry", because a retry reads the same bytes.
- **Absent**: read the member exactly as before. Every snapshot written
  before this section existed has none, so absence is UNVERIFIED, never a
  failure and never a pass.
- **Unknown version or algorithm**: refuse. A digest a reader cannot check
  must not be reported as one it did.

Why a footer inside the member rather than a digest map in `meta.json` or a
sidecar: `latest/` is overwritten member by member with `meta.json` last,
and the shard legitimately keeps an older manifest while writing newer
partition blobs (the codebook-loss export guard). A digest recorded anywhere
but the member itself goes stale against its member in those states and
would refuse boots that restore correctly. A footer is replaced by the same
write that replaces its member. What it does NOT detect is a whole member
replaced by a different valid one; set consistency is the generation
COMMIT's job.

Rollback compatibility: the footer is a zstd SKIPPABLE frame, so a reader
decompressing a compressed member skips it by the zstd specification. Every
uncompressed member parser in the shard reads a prefix and stops at its last
known section, so a pre-§3.10 image restores a footed tree unchanged.
`msf-read`'s partition parser refused trailing bytes and was updated in the
same change.

Writer switch: `MVS_SNAPSHOT_DIGEST`. Unset or `on` (the default since
2026-11-01) writes footers and verifies present ones. `verify` writes no footer
and verifies present ones, the lever back if the hash cost on a plane matters.
`off` writes none and verifies none, still stripping footers so every parser
sees the body. Unrecognised values mean the default. Until 2026-11-01 the
default was `verify` (readers first), and no plane ever set `on`, so no member
carried a footer: a partition blob corrupted in place with its size unchanged
restored COMPLETED and served damaged vectors (GS-12 row 32i, local run
41268620925). Every image serving since 2026-09-25 reads footers, which is
what made `on` safe as the default. The shard reports what
it did on `/metrics` as `mvs_shard_snapshot_member_digest_*`, including the
CPU seconds spent hashing on each side.

Two scope notes. The NVMe partition cache holds wire bytes, footer included;
a cached copy that fails its digest is treated as a local disk fault and
re-fetched rather than refused, and a remote copy that fails is refused and
never cached. The generation-pinned streaming keyword load verifies the
object over the windows its index walk reads; the per-field range reads that
follow are separate fetches and are not individually covered.

- **I14 member digests.** Every member that carries a §3.10 footer hashes to
  it. `mvs fsck` reports FAIL naming each member that does not (or whose
  footer it cannot check), PASS when at least one member verified and none
  failed (unfooted members counted in the detail), and COULD NOT MEASURE when
  no member carries a footer.

## 4. Invariants (the validator's rule set)

Every rule below is checkable from the objects alone, without the shard.
Each has drawn blood in production; the incident that motivates it is cited
so nobody relaxes a rule without knowing what it caught.

- **I1 pairing.** For every partition blob: physical rows equal live point
  ids (ids minus deleted). Ids without a matching row or code are
  unsearchable while remaining countable.
- **I2 parts-sum.** For a single-vector namespace: the sum of live rows
  across partitions equals the payload store's point count within the
  declared band (the band gate gate; the reconciliation clauses in
  nightly_regression.py are the reference implementation).
- **I3 manifest honesty.** Every name in `partition_files` has a blob object,
  and every blob object under `partitions/` is named in `partition_files`
  (the phantom-row class phantom class, the never-exported-children class never-exported-children class). Counts are
  checkable only in AGGREGATE: `partition_count` equals `partition_files.len()`
  equals the object count, and `total_points` equals the summed live rows
  across blobs after accounting for pending buffers. CORRECTED 2026-09-02: this rule previously said "declared point_count matches the blob's
  live rows", which reads as per-partition and is not implementable. The
  manifest declares no per-partition count (§3.3), so a validator can only
  reach a per-partition claim by opening every blob.
- **I4 frontier monotonicity.** `last_compacted_seq` never exceeds the WAL
  shipped highwater, and successive snapshots never regress it (the forged-marker rule
  forged-marker rule: a stamp too low re-replays, a stamp too high loses
  writes).
- **I5 WAL contiguity.** Shipped segments cover `last_compacted_seq`
  forward to the highwater with no gaps. A gap above the snapshot frontier
  makes every later segment unreplayable (the dead-lineage incident dead-lineage shape).
- **I6 checksum.** shard.bin's trailer verifies when present.
- **I7 format identity.** `meta.json.format` is a known value; unknown
  values refuse loudly.
- **I8 leader freshness.** leader.json parses and its epoch is within TTL,
  or the dataset is explicitly leaderless.
- **I11 lineage closure.** Defined in §3.7; listed here so the validator's
  rule set stays one list. (I9 codebook presence is proposed in §4b; I10
  artifact reachability is proposed in
  Mixpeek's point-in-time recovery design (internal) §5.)
- **I12 serving integrity.** Defined in §3.9: the serving head resolves to
  a valid prefix and a recorded lineage.
- **I13 self-identity.** Defined in §3.1: identity-bearing artifacts name
  the prefix pair their bytes sit under, strict in both directions, made
  fork-compatible by the fork's identity re-stamp.
- **I14 member digests.** Defined in §3.10: a member carrying a digest footer
  hashes to it; a member without one is unverified, not failed.

## 4b. Compute pushdown (forward design, v1.1 markers)

The vision's direction is compute traveling to the data (VISION.md sections
2 and 6), and the format is where that lands. Four additions keep the
layout pushdown-ready; none changes v1 objects:

- **Compute artifacts as format citizens.** HILL codebooks (and later the
  per-namespace projection head and learned partition selector) get named
  objects under the prefix, plus invariant I9: every codebook version
  stamped in meta.json exists as an object and hash-matches. A restored
  namespace must never serve with a routing table the format cannot
  account for.
- **The centroid table as a contract.** Planners read routing structure
  without blob bodies today (the preamble table above); v1.1 promises it,
  either as the pinned preamble offsets or a dedicated centroid object.
- **Storage-class placement, not foreign delegation.** All durable tiers
  are THIS layout on commodity object storage, tiered by the store's
  native storage classes (corrected 2026-08-26: no proprietary
  storage service in any tier; earlier drafts placed warm data on S3
  Vectors). The v1.1 addition is a placement annotation recording each
  partition's intended storage class, so a planner reading the prefix
  knows retrieval cost up front. One format across every tier is also the
  portability story: the same prefix serves from GCS, S3, MinIO, or our
  own datacenter racks (mixpeek.com/datacenter).
- **Filter-index semantics.** keyword_indexes.bin gets the same pinning
  treatment as the vector side so in-store filter pushdown is
  contract-backed rather than implementation-defined.

## 5. Compatibility rules

- The `format` string names the layout generation. Additive JSON keys and
  new extra-keys do not bump it. A change that alters an envelope, a body
  version's meaning, or an invariant bumps it, and readers refuse forward
  versions.
- Partition body versions (v3, v4) evolve independently under the same
  format string; refusal of unknown body versions is the compat mechanism.
- Snapshots under `versions/` are immutable once written.
- The §3.10 digest footer is ADDITIVE and does not bump `format`: it is
  optional per member, recognised only by its own magic, tag and length, and
  shaped so pre-§3.10 readers ignore it. Readers strip a recognised footer
  before applying any layout rule, including §3.4's trailing-bytes refusal.

## 6. Operations defined over the format

- **validate** (`mvs fsck`): run I1 through I8 against a prefix. Exit
  semantics follow the repo's convention: clean, findings, and instrument
  failure are distinct codes.
- **copy**: replicate a prefix to another bucket or plane; validity is
  preserved because objects are immutable at rest (the namespace copy change CopyNamespace is
  the implementation home).
- **merge**: document-id-level union of two lineages, the operation the dead-lineage incident
  needs; defined as copy plus per-id reconciliation with the newer write
  winning per id and a report of both-sided ids.
- **export**: a `.mvs` prefix IS the export artifact. A customer handed the
  prefix and this spec can read their data without us.

## 7. Open items before v1 freezes

1. Pin the full meta.json extra-key set (each snapshot call site).
2. Pin the v3 and v4 partition body field tables from serialize_partition.
3. ~~Pin the WAL entry encoding (WalOp serialization) or scope v1 to treat
   segments as opaque-but-contiguous, deferring entry decoding to v1.1.~~
   RESOLVED 2026-09-03: pinned as §3.5.1, including the v2 definition.

   **A SECOND DECODER INHERITS THE WHOLE DISCIPLINE ON ITS FIRST COMMIT.**
   `msf-read` decodes no WAL entries today, which is why the v2 work had no
   cross-crate exposure. Two threads converge on changing that: the I5
   abutment check in §3.5.1 needs a validator that reads a segment's last
   entry to learn its true `to_seq`, and bounded replay needs the same read
   to answer `to_seq` for a target. The day either lands, the new decoder
   needs all of this FROM BIRTH rather than as a retrofit:

   - the supported-version SET, as literals, never equality with a written
     version and never `&[WRITE_VERSION]`;
   - all six wire shapes, including the two legacy ones, with the versioned
     map arm tried before the legacy map arm (serde's untagged matching
     ignores unknown map fields, so a v1 map otherwise matches the legacy
     arm by dropping `version` and skips the version check entirely);
   - arity that follows the version field, 3 for v1 and 4 for v2;
   - a versionless entry decoding as v1, with no stamp acquired at decode;
   - a POSITIONAL payload carries no field names, so element N may be read
     SEMANTICALLY (a point id, a hash) only for a variant KNOWN to hold it
     there. Added 2026-09-04 by this discipline's first implementation
     catching itself: a `point_id_of` that took element 0 for every
     variant reported `SetCodebook`'s index name as a point id, and
     `history --point default` would have matched every codebook change
     on an index named `default` while looking entirely ordinary. The
     fixtures could not catch it, because every fixture built its payload
     as a MAP and the positional path was never exercised; the round-trip
     against the real writer is what caught it. A semantic accessor over
     positional payloads requires a variant vocabulary, and that is the
     one place a reader needs one.

   Retrofitting these is worse than it sounds, because each one fails
   SILENTLY in the direction of accepting something: a missing version check
   reads an unknown future entry as valid, and a legacy-arm collision drops
   the version rather than erroring. Raised by the MVS team on the v2 reader change
   review, recorded here rather than on the card so the next decoder's
   author meets it in the spec they are implementing.
4. ~~Decide whether the physical-default multiplexing (section 1) gets a
   first-class namespace map object; today it is implicit in the namespace
   index blob.~~ RESOLVED 2026-09-03 by split (§3.9): tenant-multiplex
   membership stays in the namespace index blob deliberately (it versions
   with the data); serving resolution, the half the serving chain change actually needed,
   becomes the first-class create-only serving chain.

4b. ~~**Name the object layout for a content-addressed artifact a control op
   references** (`SetCodebook`'s `codebook_hash`, the control-op artifact check).~~ RESOLVED
   2026-09-03: §3.8. Key is `artifacts/N/S/sha256/<hex>` over exact bytes,
   no envelope, create-only, per-dataset scope, reachability-only
   retention. The incomplete-graph refusal in I10's walk (fca47381f1) can
   now build keys; the refusal stays as the answer for any reference whose
   hash does NOT resolve under §3.8's rule. (The original item text argued
   why the consumer refused rather than inventing this convention locally;
   that reasoning was correct and is preserved in the card trail.)
5. Build `mvs fsck` and wire it into the nightly as the executable form of
   this document (the decision doc's item 3).
