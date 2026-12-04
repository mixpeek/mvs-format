# msf-read

A standalone reader, validator and inspector for the `.mvs` snapshot format
(MSF v1). It parses a `.mvs` prefix without linking the MVS shard.

That last clause is the point. Mixpeek's docs make a claim:
hand a customer their `.mvs` prefix and the spec, and they can read their data
without us. The claim is only true if something reads the format without the
shard binary, so this crate does not depend on `mvs-shard` and must not start.
The round-trip test that pins the two parsers together lives in `shard-rs` and
depends on this crate, never the reverse.

## Commands

```
mvs --root <dir>    --namespace <ns> --shard <s> fsck [--json]
mvs --bucket <name> --namespace <ns> --shard <s> inspect
mvs --s3-bucket <name> --store-prefix <p> --namespace <ns> v2-fsck --strict
mvs --root <dir>    --namespace <ns> --shard <s> dump --index <name>
```

`--root` reads a local tree, `--bucket` reads GCS, `--s3-bucket` reads S3 or any
S3-compatible store (`AWS_ENDPOINT_URL` names it; CI reads the corpus from RustFS
this way). `--store-prefix` defaults to `mvs`, which is what every deployed plane
writes.

### Exit codes

| code | meaning |
|---|---|
| 0 | checks ran, nothing failed |
| 1 | checks ran and found problems (or `--strict` and something was unmeasured) |
| 2 | the run itself failed: unreadable prefix, or no `.mvs` objects at the target |

The third code is load-bearing. A validator that cannot separate "I checked and
found nothing" from "I could not check" reports its own blindness as a verdict.

Two invariants cannot conclude on a well-formed v1 tree, by the format's own
admission (I5's interior and I10's integrity half, both below), so exiting 2 on
any unmeasured verdict would mean a healthy prefix always reports instrument
failure and an operator learns to ignore the code. Instead every unmeasured
verdict is printed as `could_not_measure`, counted on its own line and carried in
`--json`; `--strict` makes any of them non-zero, which is the right default for a
nightly and the wrong one for a human at a terminal.

An EMPTY prefix exits 2 rather than 0. Point `fsck` at the wrong bucket,
namespace or shard and every check returns `could_not_measure` for want of an
input: nothing fails, and without that guard the report reads as a healthy tree.
Those are the three easiest things to mistype.

## What `fsck` checks

MSF-SPEC §4, invariants I1 through I8. Each is checkable from the objects alone.

| invariant | what it catches |
|---|---|
| I1 pairing | ids with no physical row: countable and unsearchable |
| I2 parts-sum | live rows against the declared point count |
| I3 manifest honesty | blobs named but absent, blobs present but unnamed |
| I4 frontier monotonicity | a compaction frontier above the shipped highwater, which loses writes |
| I5 WAL contiguity | **partial, see below** |
| I6 checksum | `shard.bin`'s inline trailer |
| I7 format identity | an unrecognised `format` value refuses loudly |
| I8 leader freshness | a lease older than its TTL |
| I10 artifact reachability | a referenced artifact that does not exist, or whose recorded hash does not match |
| I14 member digests | a component member whose bytes no longer hash to its §3.10 digest footer. Members without a footer are unverified: a tree with none reports `could_not_measure` |
| I16 generation-owned blobs | a `blobs/` key two generations name with different contents, or a named blob whose size or footer digest no longer matches what its generation recorded (plan 4.32: it was rewritten in place). A tree whose generations name no blobs reports `could_not_measure` |

## Two limits, stated rather than implied

**I5 is partial by construction.** The invariant is that shipped segments cover
`last_compacted_seq` forward to the highwater with no gaps. Object names carry
each segment's `from_seq` and no segment's `to_seq`, so a gap between one
segment's end and the next one's start cannot be seen from the listing. Closing
it needs the WAL entry encoding, which MSF-SPEC §7 open item 3 leaves unpinned
and explicitly allows v1 to defer. So `fsck` checks the endpoints, fails when the
oldest segment starts above the replay floor, and reports the interior as
`could_not_measure`. It does not implement something I5-shaped and call it I5.

**I2 compares against `meta.json`, not `payloads.bin`.** The payload blob's
encoding is §7 open item 1 and is not pinned, so the index side is compared to
the DECLARED point count. A meta that lies agrees with itself here.

**I10's integrity half needs a hash to check against.** The rule it enforces is
design §3's: a control event may reference an immutable artifact by content hash,
and that artifact must stay retained for every PITR point referencing it, or the
event is present and unreplayable. Existence is checkable for every reference
today. Integrity is not, because every reference a v1 tree carries is BY NAME:
the payload chain names keys and hashes nothing. So the integrity half reports
`could_not_measure` until hash-stamped references exist. The parser already
accepts them (`referenced_artifacts`, the §4b I9 shape), so the card that starts
emitting them adds a producer rather than a reader.

Every member reader strips a recognised §3.10 digest footer before parsing, so
the format parsers see the same bytes whether or not the writer sealed them.
The shard writes footers only where `MVS_SNAPSHOT_DIGEST=on` is set; its default
is `verify`, which writes none. So this reader has to be deployed wherever a
plane is validated BEFORE that plane is switched to `on`, and until then I14
reports `could_not_measure` on that plane's trees.
`dump` refuses a partition blob whose footer does not verify rather than
printing rows from damaged bytes.

`dump` has the same boundary: it emits what the index side knows (point id,
partition, row, and which code kinds that row carries) and no payload fields.

## Why the parsers are written twice

These are second readers, written from MSF-SPEC rather than by sharing code with
the writer. A shared parser agrees with the writer by construction and can
therefore never detect that the spec is wrong.

It already has been. The §3.4 byte table called partition blobs "headerless" and
placed `partition_id` at offset 0, shifting every field by eight bytes and
swapping two sections; it was corrected on 2026-09-02. Anything built from the
old table read garbage without erroring. The round-trip test in `shard-rs`
(`tests/msf_read_round_trip.rs`) is what keeps the two in step: it feeds this
parser the real serializer's output and fails if they drift.
