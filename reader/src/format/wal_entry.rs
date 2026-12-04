//! WAL entry decoding, per MSF-SPEC 3.5.1 (PINNED 2026-09-03, closing §7 open
//! item 3).
//!
//! Frame layout, from the spec's table:
//!
//! | offset | field    | encoding                                              |
//! |--------|----------|-------------------------------------------------------|
//! | 0      | raw_len  | u32le; bit 31 CRC flag, bit 30 batch flag, low 30 bits the length |
//! | 4      | crc32    | u32le over the body, present when the CRC flag is set |
//! | 8      | body     | MessagePack of `WalEntry`, or of an array of them when bit 30 is set |
//!
//! A BATCH FRAME (bit 30) carries one multi-entry append under one CRC, so a
//! writer that dies part way through it leaves a torn tail with NONE of the
//! batch's entries rather than a valid-looking prefix. This reader flattens a
//! batch into its entries in order, so every caller sees the entry stream a
//! per-entry segment would give it.
//!
//! THIS READER DECODES STRUCTURALLY, NOT INTO A TYPED ENUM, and that is a
//! deliberate difference from the shard's decoder rather than a shortcut.
//!
//! The spec says a reader whose vocabulary lacks a `WalOp` variant "does not
//! skip the field, it fails to decode the entry", so completeness is a
//! precondition for the SHARD, which must execute the op. This crate inspects.
//! An inspector that fails a whole entry because a future build added a variant
//! is worse than useless at the one moment it is needed, which is when somebody
//! is holding a segment they do not understand. `rmp_serde` writes an externally
//! tagged enum as a one-entry map keyed by the variant NAME, so reading the key
//! gives an inspector the op's identity without any vocabulary at all, and a
//! variant this build has never heard of renders as its own name.
//!
//! So the failure mode here degrades to LESS INFORMATION rather than to NO
//! information, which is the correct trade for a validator and the wrong one for
//! a replayer.
//!
//! ALL FOUR WIRE SHAPES ARE LOAD-BEARING HISTORY. `rmp_serde::to_vec` is the
//! compact form, so a current entry reaches disk as a positional ARRAY whose
//! arity follows the version: v1 is `[version, seq, op]` and v2 is
//! `[version, seq, occurred_at, op]`. Entries predating the version field decode
//! through the legacy arms, and map forms exist because a non-compact serializer
//! produces them. A conforming reader implements all four.

use anyhow::{bail, Context, Result};
use rmpv::Value;
use serde::Serialize;

const CRC_FLAG: u32 = 0x8000_0000;
/// MSF-SPEC 3.5.1: bit 30 marks a batch frame. It was part of the length on
/// every frame written before it existed and always zero there, since no
/// single entry reaches 1 GiB.
const BATCH_FLAG: u32 = 0x4000_0000;
const LEN_MASK: u32 = !(CRC_FLAG | BATCH_FLAG);

/// What an inspector can say about one entry without a vocabulary.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub seq: u64,
    /// `None` for an entry with no version field.
    ///
    /// AN ABSENT VERSION IS v1, NEVER "what this build writes". The pre-bump
    /// decoder labelled it with the current write version, which was
    /// indistinguishable from correct while that version was 1 and became a lie
    /// at the bump. Carried as `None` here so a caller can tell "explicitly v1"
    /// from "predates the field", which are different facts about the history.
    pub version: Option<u8>,
    /// Unix milliseconds at the instant the writer assigned `seq`, v2 only.
    ///
    /// `None` means the entry predates the field, NEVER "at the epoch". A zero
    /// sentinel would resolve as 1970-01-01, sort below every real target, and
    /// read as a valid answer to `--at T` for every T.
    pub occurred_at: Option<u64>,
    /// The `WalOp` variant name as it appears on the wire.
    pub op: String,
    /// Content-addressed artifacts this op REFERENCES (MSF-SPEC 3.8), lowercase
    /// hex sha256, in the order the op names them.
    ///
    /// THESE ARE INVISIBLE TO A MANIFEST WALK. A codebook named only by a
    /// `SetCodebook` entry is reachable from the WAL and from nowhere else, so a
    /// validator whose I10 root set stops at `meta` reports a healthy tree while
    /// the artifact a retained restore point needs is unprotected. Extracting
    /// them here is what lets the root set reach them.
    ///
    /// MALFORMED REFERENCES ARE NOT CARRIED. 3.8 makes references lowercase-only
    /// and fixed-length, and says a malformed one is unplaceable rather than
    /// normalisable: a reader that lowercases mints a SECOND key for the same
    /// bytes, at which point a sweep deletes the copy nobody is holding. They
    /// land in `malformed_artifact_refs` instead, which is a finding rather than
    /// an absence.
    pub artifact_refs: Vec<String>,
    /// References that name no placeable key. Reported, never normalised.
    pub malformed_artifact_refs: Vec<String>,
    /// The point this entry concerns, when the op names one. Absent for
    /// filter-scoped and control-plane ops, which is a real distinction: a
    /// DeleteByFilter may have removed the point you are asking about and
    /// reporting no point id is the honest answer rather than an empty string.
    pub point_id: Option<String>,
}

impl Entry {
    /// v1 and versionless entries carry no control-plane vocabulary, so a
    /// control op can only appear at v2 or above.
    pub fn is_control_plane(&self) -> bool {
        matches!(
            self.op.as_str(),
            "CreateIndex"
                | "DropIndex"
                | "SetIndexConfig"
                | "SetCodebook"
                | "SetQuantizationPolicy"
        )
    }
}

/// Walk a sealed segment's frames.
///
/// A TORN TAIL IS NOT A CORRUPT SEGMENT. A writer appends frame-at-a-time and a
/// crash can leave a partial one, so a truncated final frame stops the walk and
/// returns what was read, with the count reported separately. Failing the whole
/// segment there would make every crash look like data loss.
///
/// A CRC MISMATCH IS DIFFERENT and does fail, because the bytes claim to be a
/// complete frame and are not what was written. Silently returning a
/// mis-decoded entry is how a restore installs the wrong state.
pub fn parse_segment(bytes: &[u8]) -> Result<Segment> {
    let mut entries = Vec::new();
    let mut pos = 0usize;
    let mut torn_tail_bytes = 0usize;
    while pos < bytes.len() {
        if bytes.len() - pos < 4 {
            torn_tail_bytes = bytes.len() - pos;
            break;
        }
        let raw = u32::from_le_bytes(bytes[pos..pos + 4].try_into().unwrap());
        let len = (raw & LEN_MASK) as usize;
        let has_crc = raw & CRC_FLAG != 0;
        let is_batch = raw & BATCH_FLAG != 0;
        let header = if has_crc { 8 } else { 4 };
        if bytes.len() - pos < header + len {
            torn_tail_bytes = bytes.len() - pos;
            break;
        }
        let body = &bytes[pos + header..pos + header + len];
        if has_crc {
            let want = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap());
            let got = crc32fast::hash(body);
            if want != got {
                bail!(
                    "WAL frame at byte {pos} fails its CRC (header says {want:#010x}, body \
                     hashes to {got:#010x}). The frame claims to be complete, so this is \
                     corruption rather than a torn tail, and decoding it anyway is how a \
                     restore installs bytes nobody wrote"
                );
            }
        }
        if is_batch {
            if !has_crc {
                bail!(
                    "WAL batch frame at byte {pos} has no CRC. Every batch writer sets the \
                     CRC flag, so a batch without one is corruption"
                );
            }
            entries.extend(
                decode_batch(body).with_context(|| format!("WAL batch frame at byte {pos}"))?,
            );
        } else {
            entries.push(decode_entry(body).with_context(|| format!("WAL frame at byte {pos}"))?);
        }
        pos += header + len;
    }
    Ok(Segment {
        entries,
        torn_tail_bytes,
    })
}

#[derive(Clone, Debug, Serialize)]
pub struct Segment {
    pub entries: Vec<Entry>,
    /// Bytes at the end that do not form a complete frame. Nonzero is a writer
    /// that died mid-append, which is expected and recoverable.
    pub torn_tail_bytes: usize,
}

/// Decode one entry body, accepting all four wire shapes.
pub fn decode_entry(body: &[u8]) -> Result<Entry> {
    let v: Value = rmpv::decode::read_value(&mut &body[..])
        .map_err(|e| anyhow::anyhow!("entry body is not MessagePack: {e}"))?;
    entry_from_value(&v)
}

/// Decode a batch frame body: a MessagePack array whose elements are each one
/// entry in any of the four wire shapes, returned in order.
pub fn decode_batch(body: &[u8]) -> Result<Vec<Entry>> {
    let mut rest = body;
    let v: Value = rmpv::decode::read_value(&mut rest)
        .map_err(|e| anyhow::anyhow!("batch body is not MessagePack: {e}"))?;
    if !rest.is_empty() {
        bail!(
            "batch body has {} bytes after its array; the CRC covered them, so the \
             writer put them there, and guessing what they are would drop or invent entries",
            rest.len()
        );
    }
    let Value::Array(items) = v else {
        bail!(
            "batch body is {} rather than the array of entries MSF-SPEC 3.5.1 pins",
            type_name(&v)
        );
    };
    items
        .iter()
        .enumerate()
        .map(|(i, item)| entry_from_value(item).with_context(|| format!("batch element {i}")))
        .collect()
}

/// One entry from an already-decoded value, accepting all four wire shapes.
fn entry_from_value(v: &Value) -> Result<Entry> {
    match v {
        Value::Array(a) => decode_array(a),
        Value::Map(m) => decode_map(m),
        other => bail!(
            "entry body is neither an array nor a map ({}), so it is none of the four \
             wire shapes MSF-SPEC 3.5.1 pins",
            type_name(other)
        ),
    }
}

/// The COMPACT forms. Arity follows the version, which is the whole reason a v1
/// reader cannot simply ignore a v2 entry's extra field.
fn decode_array(a: &[Value]) -> Result<Entry> {
    match a.len() {
        // v1: [version, seq, op]
        3 => {
            let version = as_u8(&a[0]);
            let (op, point_id, artifact_refs, malformed_artifact_refs) = op_of(&a[2])?;
            Ok(Entry {
                seq: as_u64(&a[1]).context("v1 entry seq")?,
                version,
                occurred_at: None,
                op,
                point_id,
                artifact_refs,
                malformed_artifact_refs,
            })
        }
        // v2: [version, seq, occurred_at, op]
        4 => {
            let (op, point_id, artifact_refs, malformed_artifact_refs) = op_of(&a[3])?;
            Ok(Entry {
                seq: as_u64(&a[1]).context("v2 entry seq")?,
                version: as_u8(&a[0]),
                occurred_at: match &a[2] {
                    Value::Nil => None,
                    other => as_u64(other),
                },
                op,
                point_id,
                artifact_refs,
                malformed_artifact_refs,
            })
        }
        // A LEGACY tuple with no version field: [seq, op].
        2 => {
            let (op, point_id, artifact_refs, malformed_artifact_refs) = op_of(&a[1])?;
            Ok(Entry {
                seq: as_u64(&a[0]).context("legacy entry seq")?,
                version: None,
                occurred_at: None,
                op,
                point_id,
                artifact_refs,
                malformed_artifact_refs,
            })
        }
        n => bail!(
            "entry array has {n} elements; MSF-SPEC 3.5.1 pins 2 (legacy), 3 (v1) and \
             4 (v2). An unknown arity is a version this reader does not implement, and \
             guessing which fields it holds would mislabel the entry"
        ),
    }
}

/// The MAP forms, versioned and legacy.
fn decode_map(m: &[(Value, Value)]) -> Result<Entry> {
    let get = |k: &str| {
        m.iter()
            .find(|(kk, _)| kk.as_str() == Some(k))
            .map(|(_, v)| v)
    };
    let op_v = get("op").context("entry map has no `op` field")?;
    let (op, point_id, artifact_refs, malformed_artifact_refs) = op_of(op_v)?;
    Ok(Entry {
        seq: get("seq")
            .and_then(as_u64)
            .context("entry map has no `seq`")?,
        version: get("version").and_then(as_u8),
        occurred_at: get("occurred_at").and_then(|v| match v {
            Value::Nil => None,
            other => as_u64(other),
        }),
        op,
        point_id,
        artifact_refs,
        malformed_artifact_refs,
    })
}

/// An externally tagged enum is a ONE-ENTRY MAP KEYED BY THE VARIANT NAME
/// (measured in the spec: `81 a6 "Delete" ...`). Reading the key is what lets
/// this reader name an op it has never heard of.
///
/// A UNIT variant serializes as a bare string rather than a map, so that shape
/// is accepted too. No current variant is a unit, and rejecting it would make
/// the reader fail on the first one somebody adds.
type OpFacts = (String, Option<String>, Vec<String>, Vec<String>);

fn op_of(v: &Value) -> Result<OpFacts> {
    match v {
        Value::String(s) => Ok((
            s.as_str()
                .context("op variant name is not valid UTF-8")?
                .to_string(),
            None,
            Vec::new(),
            Vec::new(),
        )),
        Value::Map(m) if m.len() == 1 => {
            let (k, payload) = &m[0];
            let name = k
                .as_str()
                .context(
                    "op variant key is not a string; an externally tagged enum \
                          keys its map by the variant NAME",
                )?
                .to_string();
            let point = point_id_of(&name, payload);
            let (refs, malformed) = artifact_refs_of(&name, payload);
            Ok((name, point, refs, malformed))
        }
        other => bail!(
            "op is {} rather than the one-entry map or bare string an externally tagged \
             enum produces",
            type_name(other)
        ),
    }
}

/// Variants whose FIRST positional field is `point_id`.
///
/// A POSITIONAL PAYLOAD CARRIES NO FIELD NAMES, so this is the one place the
/// reader needs a vocabulary, and it is used only to decide whether element 0
/// means what the name would have said. Everywhere else the variant name is read
/// off the wire and an unknown one still renders.
///
/// MEASURED, NOT ASSUMED, and the assumption it replaces was wrong in the
/// dangerous direction. The first version of this function took element 0 for
/// every variant, so `SetCodebook { index_name, codebook_hash }` reported its
/// INDEX NAME as a point id. `mvs history --point default` would then have
/// matched every codebook change on an index called `default`, and the output
/// would have looked entirely ordinary.
/// Which field of which variant carries a content-addressed artifact reference,
/// and where it sits when the payload is POSITIONAL.
///
/// The same rule as `POINT_ID_FIRST` and for the same measured reason: a
/// positional payload has no field names, so an index may only be read as an
/// artifact hash for a variant known to hold one there. Guessing would file a
/// codebook's INDEX NAME as an artifact reference, which reads as a
/// content-addressed key that will never be found.
const ARTIFACT_REF_FIELDS: &[(&str, &str, usize)] = &[
    // (variant, field name in the map form, index in the positional form)
    ("SetCodebook", "codebook_hash", 1),
];

const POINT_ID_FIRST: &[&str] = &["Upsert", "Delete", "UpdatePayload", "DeletePayloadKeys"];

/// Pull `point_id` out of a variant payload, in either the map or the compact
/// positional form.
///
/// Absent is a legitimate answer and must stay distinguishable from a wrong one:
/// filter-scoped and control-plane ops name no point, and so does any variant
/// this build has not heard of when its payload is positional. Guessing there
/// puts a field with a different meaning under the `point_id` label, which is
/// worse than reporting nothing because a caller cannot tell it happened.
fn point_id_of(op_name: &str, payload: &Value) -> Option<String> {
    match payload {
        Value::Map(fields) => fields
            .iter()
            .find(|(k, _)| k.as_str() == Some("point_id"))
            .and_then(|(_, v)| v.as_str())
            .map(str::to_string),
        Value::Array(a) if POINT_ID_FIRST.contains(&op_name) => {
            a.first().and_then(|v| v.as_str()).map(str::to_string)
        }
        _ => None,
    }
}

/// MSF-SPEC 3.8 — the hex of a reference this build can PLACE, or `None`.
///
/// TWO FORMS RESOLVE AND ONLY TWO. A bare 64-hex string means sha256, and
/// `sha256:<hex>` is the explicit spelling of the same thing. Any other
/// `<algo>:<hex>` is RESERVED so a future algorithm becomes a new path segment
/// rather than a reinterpretation of existing references, and guessing at one
/// would invent a key that protects nothing while looking like protection.
///
/// LOWERCASE ONLY. An uppercase reference names the same BYTES but a different
/// KEY, and two keys for one artifact is a sweep deleting the copy nobody is
/// holding. Malformed, never normalised.
///
/// This mirrors `ObjectStore::artifact_key` in shard-rs deliberately, and the
/// two are pinned against each other by an agreement test rather than by a
/// shared type. The first version here accepted only the bare form and would
/// have filed every `sha256:`-prefixed reference as malformed, which reads as a
/// broken graph rather than as a reader that is behind.
pub fn placeable_sha256_hex(reference: &str) -> Option<&str> {
    let hex = match reference.split_once(':') {
        None => reference,
        Some(("sha256", hex)) => hex,
        Some(_) => return None,
    };
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    if hex.bytes().any(|b| b.is_ascii_uppercase()) {
        return None;
    }
    Some(hex)
}

/// Pull every artifact reference an op names, split into placeable and not.
fn artifact_refs_of(op_name: &str, payload: &Value) -> (Vec<String>, Vec<String>) {
    let mut good = Vec::new();
    let mut bad = Vec::new();
    for (variant, field, idx) in ARTIFACT_REF_FIELDS {
        if *variant != op_name {
            continue;
        }
        let raw = match payload {
            Value::Map(fields) => fields
                .iter()
                .find(|(k, _)| k.as_str() == Some(*field))
                .and_then(|(_, v)| v.as_str())
                .map(str::to_string),
            Value::Array(a) => a.get(*idx).and_then(|v| v.as_str()).map(str::to_string),
            _ => None,
        };
        if let Some(r) = raw {
            // The HEX is what keys the object, so a `sha256:`-prefixed
            // reference and its bare form resolve to one key rather than two.
            match placeable_sha256_hex(&r) {
                Some(hex) => good.push(hex.to_string()),
                None => bad.push(r),
            }
        }
    }
    (good, bad)
}

fn as_u64(v: &Value) -> Option<u64> {
    v.as_u64()
}

fn as_u8(v: &Value) -> Option<u8> {
    v.as_u64().and_then(|n| u8::try_from(n).ok())
}

fn type_name(v: &Value) -> &'static str {
    match v {
        Value::Nil => "nil",
        Value::Boolean(_) => "boolean",
        Value::Integer(_) => "integer",
        Value::F32(_) | Value::F64(_) => "float",
        Value::String(_) => "string",
        Value::Binary(_) => "binary",
        Value::Array(_) => "array",
        Value::Map(_) => "map",
        Value::Ext(_, _) => "ext",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(body: &[u8], with_crc: bool) -> Vec<u8> {
        let mut f = Vec::new();
        let raw = body.len() as u32 | if with_crc { CRC_FLAG } else { 0 };
        f.extend_from_slice(&raw.to_le_bytes());
        if with_crc {
            f.extend_from_slice(&crc32fast::hash(body).to_le_bytes());
        }
        f.extend_from_slice(body);
        f
    }

    fn mp(v: &Value) -> Vec<u8> {
        let mut b = Vec::new();
        rmpv::encode::write_value(&mut b, v).unwrap();
        b
    }

    fn op_map(name: &str, point: Option<&str>) -> Value {
        let payload = match point {
            Some(p) => Value::Map(vec![(Value::from("point_id"), Value::from(p))]),
            None => Value::Map(vec![]),
        };
        Value::Map(vec![(Value::from(name), payload)])
    }

    #[test]
    fn all_four_wire_shapes_decode() {
        let cases: Vec<(&str, Value, Option<u8>, Option<u64>)> = vec![
            (
                "v1 compact array",
                Value::Array(vec![
                    Value::from(1u8),
                    Value::from(7u64),
                    op_map("Delete", Some("p1")),
                ]),
                Some(1),
                None,
            ),
            (
                "v2 compact array",
                Value::Array(vec![
                    Value::from(2u8),
                    Value::from(8u64),
                    Value::from(1_700_000_000_000u64),
                    op_map("Upsert", Some("p2")),
                ]),
                Some(2),
                Some(1_700_000_000_000),
            ),
            (
                "versioned map",
                Value::Map(vec![
                    (Value::from("version"), Value::from(1u8)),
                    (Value::from("seq"), Value::from(9u64)),
                    (Value::from("op"), op_map("Delete", Some("p3"))),
                ]),
                Some(1),
                None,
            ),
            (
                "legacy map, no version field",
                Value::Map(vec![
                    (Value::from("seq"), Value::from(10u64)),
                    (Value::from("op"), op_map("Delete", Some("p4"))),
                ]),
                None,
                None,
            ),
        ];
        for (label, v, want_ver, want_at) in cases {
            let e = decode_entry(&mp(&v)).unwrap_or_else(|err| panic!("{label}: {err}"));
            assert_eq!(e.version, want_ver, "{label} version");
            assert_eq!(e.occurred_at, want_at, "{label} occurred_at");
            assert!(e.point_id.is_some(), "{label} point_id");
        }
    }

    #[test]
    fn an_absent_version_stays_absent_rather_than_becoming_this_builds_version() {
        let v = Value::Map(vec![
            (Value::from("seq"), Value::from(3u64)),
            (Value::from("op"), op_map("Delete", Some("p"))),
        ]);
        let e = decode_entry(&mp(&v)).unwrap();
        assert_eq!(
            e.version, None,
            "labelling a versionless entry with the current write version was \
             indistinguishable from correct while that version was 1 and became a lie \
             at the bump"
        );
    }

    #[test]
    fn an_unknown_op_renders_as_its_name_rather_than_failing_the_entry() {
        let v = Value::Array(vec![
            Value::from(2u8),
            Value::from(11u64),
            Value::Nil,
            op_map("SomeFutureOp", None),
        ]);
        let e = decode_entry(&mp(&v))
            .expect("an inspector must not fail an entry for a variant it has never heard of");
        assert_eq!(e.op, "SomeFutureOp");
        assert_eq!(e.point_id, None);
        // CONTROL: a known op in the same shape decodes with its point id, so
        // the None above is about the payload rather than the shape.
        let known = Value::Array(vec![
            Value::from(2u8),
            Value::from(12u64),
            Value::Nil,
            op_map("Delete", Some("p9")),
        ]);
        assert_eq!(
            decode_entry(&mp(&known)).unwrap().point_id.as_deref(),
            Some("p9")
        );
    }

    #[test]
    fn a_torn_tail_stops_the_walk_and_a_bad_crc_fails_it() {
        let good = mp(&Value::Array(vec![
            Value::from(1u8),
            Value::from(1u64),
            op_map("Delete", Some("a")),
        ]));
        let mut seg = frame(&good, true);
        let complete = parse_segment(&seg).unwrap();
        assert_eq!(complete.entries.len(), 1);
        assert_eq!(
            complete.torn_tail_bytes, 0,
            "control: a whole segment is not torn"
        );

        // A writer that died mid-append.
        seg.extend_from_slice(&frame(&good, true)[..5]);
        let torn = parse_segment(&seg).unwrap();
        assert_eq!(
            torn.entries.len(),
            1,
            "a torn tail must not discard the entries before it"
        );
        assert_eq!(torn.torn_tail_bytes, 5);

        // A frame that CLAIMS to be complete and is not what was written.
        let mut bad = frame(&good, true);
        let n = bad.len();
        bad[n - 1] ^= 0xFF;
        let err = parse_segment(&bad).expect_err("a CRC mismatch must fail");
        assert!(err.to_string().contains("CRC"), "{err}");
    }

    /// THE BLIND SPOT THE ROUND-TRIP FOUND. Every fixture above builds its op
    /// payload as a MAP, so none of them exercised the positional path, and the
    /// first version of `point_id_of` took element 0 for every variant. The
    /// cross-crate test in shard-rs caught it on real writer bytes:
    /// `SetCodebook { index_name, codebook_hash }` reported its index name as a
    /// point id, so `mvs history --point default` would have matched every
    /// codebook change on an index called `default`.
    ///
    /// Kept here as well as there because a unit test names the RULE, and the
    /// round-trip only demonstrates one instance of it.
    #[test]
    fn a_positional_payload_yields_a_point_id_only_for_variants_that_have_one() {
        let positional = |name: &str, first: &str| {
            Value::Map(vec![(
                Value::from(name),
                Value::Array(vec![Value::from(first), Value::from("other")]),
            )])
        };
        for (name, want) in [
            ("Delete", Some("p1")),
            ("Upsert", Some("p1")),
            ("UpdatePayload", Some("p1")),
            ("DeletePayloadKeys", Some("p1")),
            // These do not name a point, and element 0 means something else.
            ("SetCodebook", None),
            ("DropIndex", None),
            ("SetIndexConfig", None),
            ("SomeFutureOp", None),
        ] {
            let v = Value::Array(vec![
                Value::from(1u8),
                Value::from(1u64),
                positional(name, "p1"),
            ]);
            let e = decode_entry(&mp(&v)).unwrap_or_else(|err| panic!("{name}: {err}"));
            assert_eq!(
                e.point_id.as_deref(),
                want,
                "{name}: a positional payload carries no field names, so element 0                  may only be read as a point id for a variant known to hold one                  there. Guessing puts a differently-meaning field under the                  point_id label, which a caller cannot detect"
            );
            assert_eq!(e.op, name, "the op name must still be reported either way");
        }
    }

    #[test]
    fn an_unknown_arity_refuses_rather_than_guessing() {
        let v = Value::Array(vec![
            Value::from(3u8),
            Value::from(1u64),
            Value::Nil,
            Value::Nil,
            Value::Nil,
        ]);
        let err = decode_entry(&mp(&v)).expect_err("5 elements is no pinned shape");
        assert!(err.to_string().contains("5 elements"), "{err}");
    }

    fn v1(seq: u64, point: &str) -> Value {
        Value::Array(vec![
            Value::from(1u8),
            Value::from(seq),
            op_map("Delete", Some(point)),
        ])
    }

    fn batch_frame(items: Vec<Value>, with_crc: bool) -> Vec<u8> {
        let body = mp(&Value::Array(items));
        let mut f = frame(&body, with_crc);
        let raw = u32::from_le_bytes(f[..4].try_into().unwrap()) | BATCH_FLAG;
        f[..4].copy_from_slice(&raw.to_le_bytes());
        f
    }

    /// MSF-SPEC 3.5.1 batch frames: flattened in order, between legacy frames.
    #[test]
    fn a_batch_frame_flattens_in_order_between_legacy_frames() {
        let mut seg = frame(&mp(&v1(1, "a")), true);
        seg.extend(batch_frame((2..=4).map(|s| v1(s, "b")).collect(), true));
        seg.extend(frame(&mp(&v1(5, "c")), false));
        let parsed = parse_segment(&seg).unwrap();
        assert_eq!(
            parsed.entries.iter().map(|e| e.seq).collect::<Vec<_>>(),
            vec![1, 2, 3, 4, 5]
        );
        assert_eq!(parsed.torn_tail_bytes, 0);
    }

    /// A batch torn anywhere is a torn tail contributing ZERO of its entries.
    #[test]
    fn a_torn_batch_is_a_torn_tail_with_none_of_its_entries() {
        let head = frame(&mp(&v1(1, "a")), true);
        let batch = batch_frame((2..=9).map(|s| v1(s, "b")).collect(), true);
        for cut in 1..batch.len() {
            let mut seg = head.clone();
            seg.extend_from_slice(&batch[..cut]);
            let parsed = parse_segment(&seg).unwrap();
            assert_eq!(parsed.entries.len(), 1, "cut {cut}");
            assert_eq!(parsed.torn_tail_bytes, cut, "cut {cut}");
        }
    }

    #[test]
    fn a_batch_frame_without_a_crc_is_corruption() {
        let seg = batch_frame(vec![v1(1, "a")], false);
        let err = parse_segment(&seg).unwrap_err();
        assert!(err.to_string().contains("no CRC"), "{err}");
    }
}
