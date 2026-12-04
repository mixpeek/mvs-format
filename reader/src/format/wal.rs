//! WAL segments and the highwater marker, MSF-SPEC § 3.5.
//!
//! Sealed segments are named `{seq:010}.wal`, and that seq is the segment's
//! FROM seq (grpc.rs ships `seg.from_seq`). The highwater object records the
//! highest shipped TO seq.
//!
//! THE ASYMMETRY IS THE WHOLE STORY FOR INVARIANT I5. Object names give every
//! segment's start and no segment's end, so a gap between one segment's `to_seq`
//! and the next segment's `from_seq` cannot be seen from the listing. Closing it
//! needs the WAL entry encoding, which MSF-SPEC § 7 open item 3 has NOT pinned
//! and explicitly allows v1 to defer ("scope v1 to treat segments as
//! opaque-but-contiguous").
//!
//! So this reader implements the endpoints and reports the interior as
//! unmeasured. It does not implement something I5-shaped and call it I5.

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Highwater {
    /// Highest shipped `to_seq`. The writer enforces monotonicity on it
    /// (the frontier monotonicity rule: a backward write is refused and counted, never applied), so a
    /// reader may treat regression as corruption.
    #[serde(alias = "shipped_wal_highwater", alias = "to_seq")]
    pub highwater: u64,
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}

pub fn parse_highwater(bytes: &[u8]) -> Result<Highwater> {
    serde_json::from_slice(bytes).context("highwater.json did not parse")
}

/// The FROM seq encoded in a sealed segment's object name.
///
/// Returns `None` for any name that is not a sealed segment, so a stray object
/// under the WAL prefix is skipped rather than parsed into a seq of 0 — which
/// would read as a segment starting at the beginning of history and make a
/// coverage check pass.
pub fn segment_from_seq(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(".wal")?;
    if stem.len() != 10 || !stem.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    stem.parse().ok()
}

/// MSF-SPEC 3.5.1 — parse an abutment sidecar name, `<from:010>.<to:010>.abut`.
///
/// The sidecar is a ZERO-BYTE object whose NAME is its content, so this is the
/// whole reader: I5's interior check costs one listing and no downloads, which
/// is what keeps this crate dependency-free and the "read your data without us"
/// claim true rather than asserted.
///
/// WIDTH-CHECKED, like `segment_from_seq` beside it. The padding is what makes a
/// sidecar sort next to its segment, and a name with the right digits and the
/// wrong width is a sidecar nothing finds.
pub fn abut_sidecar_from_to(name: &str) -> Option<(u64, u64)> {
    let stem = name.strip_suffix(".abut")?;
    let (from, to) = stem.split_once('.')?;
    if from.len() != 10 || to.len() != 10 {
        return None;
    }
    if !from.bytes().chain(to.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((from.parse().ok()?, to.parse().ok()?))
}

/// leader.json, § 3.6. A HEARTBEAT: `promoted_at_epoch` advances on every
/// renewal, so one read carries no promotion history and cannot answer
/// split-brain on its own (HA_RUNBOOK's discriminator is two spaced reads).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct Leader {
    #[serde(default)]
    pub pod_identity: String,
    #[serde(default)]
    pub promoted_at_epoch: u64,
}

pub fn parse_leader(bytes: &[u8]) -> Result<Leader> {
    serde_json::from_slice(bytes).context("leader.json did not parse")
}

/// Default `MVS_LEADER_TTL_SECS`.
pub const DEFAULT_LEADER_TTL_SECS: u64 = 300;

#[cfg(test)]
mod tests {
    use super::*;

    /// the sidecar parser is WIDTH-CHECKED, not merely split.
    ///
    /// Two crates read this name and they must agree on what a sidecar IS. A
    /// lenient reader here would accept a name the shard's writer never
    /// produces and the shard's own parser rejects, so a mis-padded object
    /// would count as coverage on one side and not the other, and I5 would
    /// report a segment as sidecared that nothing else agrees is.
    ///
    /// The mutation that removed the width check SURVIVED the whole fixture
    /// suite, because every fixture writes correctly padded names. A permissive
    /// parser passes every test written by someone who only produces valid
    /// input; this is the test that has to be written on purpose.
    #[test]
    fn abut_sidecar_names_are_width_checked() {
        assert_eq!(
            abut_sidecar_from_to("0000000090.0000000200.abut"),
            Some((90, 200))
        );
        for bad in [
            "90.200.abut",
            "0000000090.200.abut",
            "90.0000000200.abut",
            "0000000090.00000002000.abut",
            "000000009x.0000000200.abut",
            "0000000090.abut",
            "0000000090.0000000200",
            "0000000090.wal",
            "abutment.ready",
        ] {
            assert_eq!(
                abut_sidecar_from_to(bad),
                None,
                "{bad:?} must not parse as a sidecar"
            );
        }
    }

    /// A segment name and a sidecar name must never both parse, or one listing
    /// counts every segment as its own abutment claim.
    #[test]
    fn a_name_is_never_both_a_segment_and_a_sidecar() {
        for n in ["0000000090.wal", "0000000090.0000000200.abut"] {
            let both = segment_from_seq(n).is_some() && abut_sidecar_from_to(n).is_some();
            assert!(!both, "{n:?} parses as both");
        }
    }
}
