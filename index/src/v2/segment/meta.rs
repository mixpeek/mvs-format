//! `P/gen/<gen_id>/meta.json` and `P/chain/<seq>.json` (design sections 1.4
//! and 6.1). JSON, because both are read once per generation and read by
//! people; every object they point to is binary and named with its size and
//! xxh3.

use std::collections::BTreeMap;

use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};

use crate::rangeread::tags::FieldTags;
use crate::v2::types::{BlockRef, GenId, NamespaceId, Position};

/// The `format` of a `meta.json` whose every key is under its own
/// namespace's prefix.
pub const META_FORMAT: u32 = 1;

/// The `format` of a `meta.json` that names keys under an ancestor's prefix
/// (a branch or a restore by time, design 9.8: Neon's branch by reference).
/// Readers of format 1 refuse it, so a build that does not know a generation
/// can borrow another namespace's blobs never serves or collects one.
pub const META_FORMAT_BRANCH: u32 = 2;

/// The `format` of a `meta.json` that names a multi-vector field
/// ([`MultiRef`], `MVS_MVF1`), without and with ancestors. Readers of
/// formats 1 and 2 refuse it: a build that does not know the field would
/// serve a multi-vector search from the tail alone, and its compactor would
/// write the next generation without the field, dropping every row's tokens.
pub const META_FORMAT_MULTI: u32 = 3;
pub const META_FORMAT_MULTI_BRANCH: u32 = 4;

/// One namespace a branch generation names keys of: the source of a fork and
/// the point it was taken at. A generation carries its base's
/// ancestors, so every generation of a branch lists the prefixes whose blobs
/// it may name, and a collector of the ancestor's prefix finds the roots it
/// must keep by reading the branches' generations.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ancestor {
    pub namespace: NamespaceId,
    /// The ancestor's generation the fork took as its base; `None` when the
    /// ancestor had no generation at or below the fork position.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gen_id: Option<GenId>,
    /// The ancestor's position the fork was taken at.
    pub position: Position,
}

/// One immutable object: its key, size and xxh3-64 of all its bytes.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ObjRef {
    pub key: String,
    pub size: u64,
    pub xxh3: u64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldMeta {
    /// Stable across generations: the id-index rows name a field by it.
    pub ordinal: u16,
    pub dim: u32,
    /// `rangeread::format::METRIC_*`.
    pub metric: u32,
    pub tags: FieldTags,
    pub head: ObjRef,
    /// The fine rows of a two-level head.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fine: Option<ObjRef>,
    pub objects: u32,
    pub clusters: u32,
    pub rows: u64,
    /// Code-section bytes a cold query probes by default (design 7.3's
    /// `code_budget`; kept here because the head's tag table refuses keys
    /// this build's `rangeread::tags` does not know).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code_budget: Option<u64>,
    /// Per base partition, its deltas oldest first ([`super::delta`]). The
    /// delta objects are in the head like any other; `rows` above counts
    /// live rows (every stored row minus the tombstoned ones).
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub deltas: BTreeMap<u32, Vec<DeltaRef>>,
}

impl FieldMeta {
    /// The base partition a placed object belongs to: itself, or the base of
    /// the delta it is.
    pub fn base_of(&self, pid: u32) -> u32 {
        self.deltas
            .iter()
            .find(|(_, ds)| ds.iter().any(|d| d.pid == Some(pid)))
            .map(|(b, _)| *b)
            .unwrap_or(pid)
    }
}

/// One delta of a base partition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeltaRef {
    /// The delta's cluster object (a placed partition of its own), or `None`
    /// for a delta that only tombstones.
    pub pid: Option<u32>,
    /// The `MVS_RRX1` sidecar: row seqs and tombstones.
    pub sidecar: ObjRef,
    pub rows: u32,
    pub dead: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunKind {
    Payload,
    Ids,
}

/// One sorted run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRef {
    pub kind: RunKind,
    pub level: u8,
    /// The frontier of the generation that wrote the run. Lookups read runs
    /// newest frontier first (invariant I18).
    pub frontier: Position,
    pub obj: ObjRef,
    /// The page table, read once and pinned per active namespace.
    pub footer: BlockRef,
    pub pages: u32,
    pub rows: u64,
    pub first_id: String,
    pub last_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PostingsKind {
    /// `MVS_RRD1` directory plus `MVS_RRK1` row sets.
    Keyword,
    /// `MVS_RRN1` value column.
    Numeric,
    /// `MVS_RRD1` plus `MVS_RRK1` with one value, the
    /// rows whose path holds a non-null value (`exists`, `is_null`), with the
    /// path's [`Census`]. Under [`super::postings::ROWS_PART`], every live
    /// row of the vector field (the universe a negation is taken from).
    Presence,
    /// `MVS_RRS1`, the path's scalar strings sorted by bytes, for
    /// lexicographic ranges (how the shard compares datetime strings,
    /// BACKE-2575) and prefixes.
    Datetime,
    /// `MVS_RRD1` plus `MVS_RRK1` keyed by word stem (the
    /// `match_words` tokenizer), for full-text word filters.
    Tokens,
}

/// One payload field's postings under one vector field.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostingsPart {
    pub kind: PostingsKind,
    /// The keyword directory; `None` for numeric postings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<ObjRef>,
    pub body: ObjRef,
    /// The footer of the numeric column or of the keyword row sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub footer: Option<BlockRef>,
    /// Distinct values (keyword) or entries (numeric).
    pub values: u64,
    /// Presence parts: what the path holds across the vector field's rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub census: Option<Census>,
    /// The universe part ([`super::postings::ROWS_PART`]): paths the build
    /// did not descend into (arrays of objects, objects past its depth), and
    /// whether every other path it saw got a presence part. Together they
    /// let a reader prove a path absent from every row.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub opaque: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub complete: Option<bool>,
    /// Keyword parts: the code copies of the values with few rows, so a filtered query scores every row of such
    /// a value from one range. Optional; a reader that ignores it answers through the row sets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copies: Option<CopiesRef>,
}

/// Code copies of a keyword part: a directory (`MVS_RRD1`, each value's region in the body) and the body. A
/// value's region is `u32 n`, `n` u64 ordinals `(head cluster << 32) | row`, then the rows' code section in the
/// field's `codes` layout, rows in ordinal order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CopiesRef {
    pub dir: ObjRef,
    pub body: ObjRef,
    /// Values copied.
    pub values: u64,
    /// Rows copied, summed over the values.
    pub rows: u64,
}

/// Rows of one vector field by the JSON type `resolve_path` gives at a path
/// (missing rows are not counted). Each count is an upper bound: a postings
/// delta adds the fold's rows and cannot subtract the rows it replaced. A
/// zero is exact, which is all a reader relies on.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Census {
    pub null: u64,
    pub string: u64,
    pub number: u64,
    pub bool: u64,
    pub object: u64,
    pub array: u64,
    /// Arrays holding any element that is not a string.
    pub array_nonstring: u64,
}

impl Census {
    pub fn add(&mut self, o: &Census) {
        self.null += o.null;
        self.string += o.string;
        self.number += o.number;
        self.bool += o.bool;
        self.object += o.object;
        self.array += o.array;
        self.array_nonstring += o.array_nonstring;
    }

    /// Count one row's value.
    pub fn count(&mut self, v: &serde_json::Value) {
        use serde_json::Value;
        match v {
            Value::Null => self.null += 1,
            Value::String(_) => self.string += 1,
            Value::Number(_) => self.number += 1,
            Value::Bool(_) => self.bool += 1,
            Value::Object(_) => self.object += 1,
            Value::Array(a) => {
                self.array += 1;
                if a.iter().any(|e| !e.is_string()) {
                    self.array_nonstring += 1;
                }
            }
        }
    }
}

/// A payload field's postings, by the vector field whose clusters they
/// address.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostingsRef {
    pub parts: BTreeMap<String, PostingsPart>,
}

/// A multi-vector field's object (`MVS_MVF1`, [`super::multi`]): the
/// object, and its three sections as digest-checked ranges of it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MultiRef {
    pub obj: ObjRef,
    /// Live rows holding the field.
    pub docs: u64,
    pub tokens: u64,
    /// f32 values held (`sum n_tokens * dim`).
    pub floats: u64,
    pub dir: BlockRef,
    pub tok8: BlockRef,
    pub tok32: BlockRef,
}

impl MultiRef {
    pub fn new(obj: ObjRef, s: &super::multi::Sections) -> Self {
        let block = |(off, len, xxh3): (u64, u64, u64)| BlockRef {
            key: obj.key.clone(),
            off,
            len: len as u32,
            xxh3,
        };
        Self {
            docs: s.docs,
            tokens: s.tokens,
            floats: s.floats,
            dir: block(s.dir),
            tok8: block(s.tok8),
            tok32: block(s.tok32),
            obj,
        }
    }

    /// The sections as [`super::multi::decode`] takes them.
    pub fn sections(&self) -> super::multi::Sections {
        let s = |b: &BlockRef| (b.off, b.len as u64, b.xxh3);
        super::multi::Sections {
            dir: s(&self.dir),
            tok8: s(&self.tok8),
            tok32: s(&self.tok32),
            docs: self.docs,
            tokens: self.tokens,
            floats: self.floats,
        }
    }
}

/// A field's BM25 index: every tantivy file by
/// its tantivy name, each an immutable blob.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bm25Ref {
    pub files: Vec<(String, ObjRef)>,
    /// Live documents in the index.
    pub docs: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Counts {
    /// Live points in the namespace.
    pub rows: u64,
    /// Live rows per vector field.
    pub per_field: BTreeMap<String, u64>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GenerationMeta {
    pub format: u32,
    pub namespace: NamespaceId,
    pub gen_id: GenId,
    pub frontier: Position,
    pub prev: Option<GenId>,
    pub fields: BTreeMap<String, FieldMeta>,
    pub payload_runs: Vec<RunRef>,
    pub id_runs: Vec<RunRef>,
    pub postings: BTreeMap<String, PostingsRef>,
    pub bm25: BTreeMap<String, Bm25Ref>,
    /// The full-text fields declared for this generation, each with
    /// why it has no index here (`None` when it has one). Empty, and absent
    /// from the JSON, when every declared field is indexed, so such a
    /// generation is byte for byte what earlier builds write. A build from
    /// before the record ignores it: its search naming no field then answers
    /// from the indexed fields alone.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub bm25_declared: BTreeMap<String, Option<String>>,
    /// Multi-vector fields, by name. Non-empty exactly when `format` is
    /// [`META_FORMAT_MULTI`] or [`META_FORMAT_MULTI_BRANCH`]; absent from the
    /// JSON otherwise, so a generation without one is byte for byte what
    /// earlier builds write.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub multi: BTreeMap<String, MultiRef>,
    /// Every blob this generation names, with size and xxh3, sorted by key.
    /// The reachability janitor deletes only what no retained generation
    /// lists here.
    pub blobs: Vec<(String, u64, u64)>,
    pub counts: Counts,
    /// A1: the WAL's running setsum at `frontier`, 64 hex
    /// ([`crate::v2::setsum`]). Empty only in a generation written before A1.
    #[serde(default)]
    pub wal_setsum: String,
    /// A1: the ops that sum covers.
    #[serde(default)]
    pub wal_ops: u64,
    /// Design 9.8: the namespaces whose prefixes this generation may name
    /// keys under, nearest first. Empty, and absent from the JSON, for a
    /// namespace that was never forked; non-empty exactly when `format` is
    /// [`META_FORMAT_BRANCH`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub ancestors: Vec<Ancestor>,
    /// the digest of the configured posted-field set this
    /// generation's postings were built under
    /// (`segment_sink::config_digest`). A fold whose configuration digests
    /// otherwise rebuilds; `None` on a generation written before the record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub postings_config: Option<u64>,
}

impl GenerationMeta {
    /// The `format` a generation with these ancestors is written as.
    pub fn format_for(ancestors: &[Ancestor]) -> u32 {
        if ancestors.is_empty() {
            META_FORMAT
        } else {
            META_FORMAT_BRANCH
        }
    }

    /// The `format` a generation with these ancestors and multi-vector
    /// fields is written as.
    pub fn format_with(ancestors: &[Ancestor], multi: &BTreeMap<String, MultiRef>) -> u32 {
        match (ancestors.is_empty(), multi.is_empty()) {
            (true, true) => META_FORMAT,
            (false, true) => META_FORMAT_BRANCH,
            (true, false) => META_FORMAT_MULTI,
            (false, false) => META_FORMAT_MULTI_BRANCH,
        }
    }

    /// Whether `key` is under this generation's own namespace or one of its
    /// ancestors' (the only prefixes a generation may name keys under).
    pub fn may_name(&self, key: &str) -> bool {
        key.starts_with(&crate::v2::keys::ns_prefix(&self.namespace))
            || self
                .ancestors
                .iter()
                .any(|a| key.starts_with(&crate::v2::keys::ns_prefix(&a.namespace)))
    }

    /// The recorded running setsum; `None` for a generation written before A1.
    pub fn wal_sum(&self) -> Result<Option<crate::v2::setsum::WalSum>> {
        crate::v2::setsum::WalSum::from_stored(&self.wal_setsum, self.wal_ops)
            .map_err(|e| anyhow::anyhow!("{}: {e}", self.gen_id.0))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec_pretty(self)?)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        let m: Self = serde_json::from_slice(bytes).context("generation meta.json")?;
        ensure!(
            (META_FORMAT..=META_FORMAT_MULTI_BRANCH).contains(&m.format),
            "generation meta format {}, this build reads {META_FORMAT} to {META_FORMAT_MULTI_BRANCH}",
            m.format
        );
        ensure!(
            m.format == Self::format_with(&m.ancestors, &m.multi),
            "generation meta format {} with {} ancestors and {} multi-vector fields: formats \
             {META_FORMAT_BRANCH} and {META_FORMAT_MULTI_BRANCH} are exactly a generation with \
             ancestors, {META_FORMAT_MULTI} and {META_FORMAT_MULTI_BRANCH} exactly one with a \
             multi-vector field",
            m.format,
            m.ancestors.len(),
            m.multi.len()
        );
        Ok(m)
    }

    /// The field ordinal `name` has, or the next free one.
    pub fn ordinal_for(&self, name: &str) -> u16 {
        self.fields.get(name).map(|f| f.ordinal).unwrap_or_else(|| {
            self.fields
                .values()
                .map(|f| f.ordinal + 1)
                .max()
                .unwrap_or(0)
        })
    }

    /// The field named by an id-index ordinal.
    pub fn field_by_ordinal(&self, ordinal: u16) -> Option<(&str, &FieldMeta)> {
        self.fields
            .iter()
            .find(|(_, f)| f.ordinal == ordinal)
            .map(|(k, f)| (k.as_str(), f))
    }
}

/// One create-only chain entry: the commit point of a generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChainEntry {
    pub seq: u64,
    pub gen_id: GenId,
    pub frontier: Position,
    pub prev: Option<GenId>,
    pub meta: ObjRef,
    /// A1: the generation's running setsum, the same as its `meta.json`'s, so
    /// a scrub of the chain alone compares cumulative sums.
    #[serde(default)]
    pub wal_setsum: String,
    #[serde(default)]
    pub wal_ops: u64,
}

impl ChainEntry {
    /// The recorded running setsum; `None` for an entry written before A1.
    pub fn wal_sum(&self) -> Result<Option<crate::v2::setsum::WalSum>> {
        crate::v2::setsum::WalSum::from_stored(&self.wal_setsum, self.wal_ops)
            .map_err(|e| anyhow::anyhow!("chain entry {}: {e}", self.seq))
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        Ok(serde_json::to_vec(self)?)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        serde_json::from_slice(bytes).context("generation chain entry")
    }
}
