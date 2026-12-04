//! `meta.json`, MSF-SPEC § 3.1.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The only format identity MSF v1 recognises. § 3.1 reader rule: refuse a
/// `format` value you do not recognise, which is invariant I7.
pub const KNOWN_FORMAT: &str = "lire_rs_v1";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Meta {
    #[serde(default)]
    pub namespace_id: String,
    #[serde(default)]
    pub shard_id: String,
    #[serde(default)]
    pub point_count: u64,
    #[serde(default)]
    pub snapshot_size: u64,
    #[serde(default)]
    pub format: String,
    #[serde(default)]
    pub created_at: Option<String>,
    #[serde(default)]
    pub snapshot_id: Option<String>,
    /// Every other key. The writer merges an `extra` object into the base and
    /// § 7 open item 1 has not yet enumerated it, so unknown keys are CARRIED
    /// rather than dropped: `mvs inspect` shows an operator what is actually in
    /// the tree, and a reader that silently discarded the unpinned half would
    /// make the tool worse than `cat` at the one job it has.
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

impl Meta {
    /// The WAL replay floor.
    ///
    /// § 3.1 reader rule, the frontier clamp clamp family: a MISSING frontier key is
    /// ZERO, never "current". Zero re-replays from the beginning, which is slow
    /// and correct; treating it as current silently drops every write above it.
    pub fn last_compacted_seq(&self) -> u64 {
        self.extra
            .get("last_compacted_seq")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    }

    /// Same rule, the keyword-index coverage frontier.
    pub fn keyword_index_covered_seq(&self) -> u64 {
        self.extra
            .get("keyword_index_covered_seq")
            .and_then(|v| v.as_u64())
            .unwrap_or(0)
    }

    /// The lazy-replay start floor a writer recorded at export (§ 3.1): every
    /// WAL entry at or below it is held by this snapshot. OPTIONAL and additive.
    /// Unlike the frontier keys above, a missing key is `None`, not zero,
    /// because it lowers no floor: a reader without it replays from the
    /// retained segments exactly as before. Zero reads as absent.
    pub fn durable_confirmed_seq(&self) -> Option<u64> {
        self.extra
            .get("durable_confirmed_seq")
            .and_then(|v| v.as_u64())
            .filter(|seq| *seq > 0)
    }

    pub fn format_is_known(&self) -> bool {
        self.format == KNOWN_FORMAT
    }
}

pub fn parse(bytes: &[u8]) -> Result<Meta> {
    serde_json::from_slice(bytes).context("meta.json did not parse as MSF v1 meta")
}

/// One artifact this snapshot REFERENCES, from `meta.json`.
///
/// Two shapes, because the tree carries two kinds of reference and I10 treats
/// them differently:
///
/// - `payload_chain` entries name a delta segment BY KEY and carry no hash.
///   Existence is checkable; integrity is not.
/// - `referenced_artifacts` is the § 4b / I9 shape (a trained artifact stamped
///   with its content hash). Both are checkable. Nothing writes it in v1, which
///   is exactly why the reader accepts it now: I10 should not need a new parser
///   the day pitr-16 starts emitting control-event references.
#[derive(Clone, Debug, PartialEq)]
pub struct ArtifactReference {
    pub key: String,
    pub sha256: Option<String>,
}

impl Meta {
    /// Payload artifacts this snapshot references: the base blob and every
    /// delta segment in the chain.
    ///
    /// A delta chain with a missing segment is a restore that replays over a
    /// hole, so these are references in the I10 sense and not merely files that
    /// happen to be nearby.
    pub fn payload_chain_refs(&self) -> Vec<ArtifactReference> {
        let Some(chain) = self.extra.get("payload_chain").and_then(|v| v.as_array()) else {
            return Vec::new();
        };
        chain
            .iter()
            .filter_map(|e| {
                e.get("key")
                    .and_then(|k| k.as_str())
                    .map(|k| ArtifactReference {
                        key: k.to_string(),
                        sha256: e.get("sha256").and_then(|h| h.as_str()).map(str::to_string),
                    })
            })
            .collect()
    }

    /// Hash-stamped artifact references (§ 4b I9 / pitr-16 control events).
    /// Empty on every v1 snapshot written today.
    pub fn referenced_artifacts(&self) -> Vec<ArtifactReference> {
        let Some(arr) = self
            .extra
            .get("referenced_artifacts")
            .and_then(|v| v.as_array())
        else {
            return Vec::new();
        };
        arr.iter()
            .filter_map(|e| {
                e.get("key")
                    .and_then(|k| k.as_str())
                    .map(|k| ArtifactReference {
                        key: k.to_string(),
                        sha256: e.get("sha256").and_then(|h| h.as_str()).map(str::to_string),
                    })
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::parse;

    #[test]
    fn durable_confirmed_seq_is_optional_and_carried() {
        let with =
            parse(br#"{"format":"lire_rs_v1","last_compacted_seq":15,"durable_confirmed_seq":10}"#)
                .expect("parses");
        assert_eq!(with.durable_confirmed_seq(), Some(10));
        assert_eq!(with.last_compacted_seq(), 15);
        let without = parse(br#"{"format":"lire_rs_v1","last_compacted_seq":15}"#).expect("parses");
        assert_eq!(without.durable_confirmed_seq(), None);
        let zero = parse(br#"{"format":"lire_rs_v1","durable_confirmed_seq":0}"#).expect("parses");
        assert_eq!(zero.durable_confirmed_seq(), None);
    }
}
