//! `history/guarantees.json` — which guarantee holds at a point in this shard's
//! history (MSF-SPEC, MVS-PITR-DESIGN §4.3: "the cutover boundary is persisted,
//! not inferred").
//!
//! An INDEPENDENT parser, like every other module here. shard-rs writes this
//! object; nothing in this crate links shard-rs, so the two implementations are
//! pinned against each other by a round-trip test in shard-rs's dev-dependency
//! on this crate rather than by sharing a type.
//!
//! THE DANGEROUS DIRECTION IS ALWAYS THE ONE THAT CLAIMS A GUARANTEE. Every
//! frontier is optional and none may default to zero: a zero frontier reads as
//! "exact from the beginning of time", which promises exactness over exactly the
//! history that does not have it. An operator restoring to a pre-bump timestamp
//! would be told the answer is exact when it came off the segment-upload
//! staircase with a segment-cadence of skew. Absent means absent, and a caller
//! degrades to legacy-approximate rather than assuming.

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};

pub const OBJECT_NAME: &str = "history/guarantees.json";
pub const SCHEMA_VERSION: u32 = 1;

/// The three frontiers, each the first seq from which its guarantee holds.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HistoryGuarantees {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// First seq from which data-plane history is exact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_history_from_seq: Option<u64>,
    /// First seq carrying `occurred_at`, so `--at T` resolves exactly at or
    /// above it and through the legacy staircase below it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exact_timestamp_history_from_seq: Option<u64>,
    /// First seq from which control-plane mutations are in the WAL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_control_history_from_seq: Option<u64>,
}

fn default_schema_version() -> u32 {
    SCHEMA_VERSION
}

/// How a `--at <ts>` target was resolved, which is the single most important
/// line of `explain` output: it is the difference between "this is the state at
/// that instant" and "this is the state at some instant within a window".
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub enum TimestampRegime {
    /// At or above `exact_timestamp_history_from_seq`: entries carry
    /// `occurred_at`, so the target is the entry whose own timestamp matches.
    Exact { from_seq: u64 },
    /// Below the frontier: entries carry no `occurred_at`, so the best available
    /// resolution is the segment that was uploaded around then. The window is
    /// the segment cadence, and it is REPORTED rather than hidden because an
    /// operator choosing a target needs to know the answer is a range.
    LegacyApproximate { frontier: Option<u64> },
}

impl HistoryGuarantees {
    /// Does a target at `seq` fall inside the exact-timestamp regime?
    ///
    /// An absent frontier answers false. That is the whole point of the
    /// `Option`: an unrecorded frontier is not a frontier at zero.
    pub fn timestamps_exact_at(&self, seq: u64) -> bool {
        self.exact_timestamp_history_from_seq
            .is_some_and(|from| seq >= from)
    }

    pub fn data_plane_exact_at(&self, seq: u64) -> bool {
        self.exact_history_from_seq.is_some_and(|from| seq >= from)
    }

    pub fn control_plane_exact_at(&self, seq: u64) -> bool {
        self.full_control_history_from_seq
            .is_some_and(|from| seq >= from)
    }

    pub fn regime_at(&self, seq: u64) -> TimestampRegime {
        match self.exact_timestamp_history_from_seq {
            Some(from) if seq >= from => TimestampRegime::Exact { from_seq: from },
            other => TimestampRegime::LegacyApproximate { frontier: other },
        }
    }

    /// The tiers that hold at `seq`, in the order §4.3 names them. Empty means
    /// legacy on every axis, which is a legitimate answer for old history and
    /// must be printed as such rather than omitted.
    pub fn tiers_at(&self, seq: u64) -> Vec<&'static str> {
        let mut t = Vec::new();
        if self.data_plane_exact_at(seq) {
            t.push("data-plane exact");
        }
        if self.timestamps_exact_at(seq) {
            t.push("timestamp exact");
        }
        if self.control_plane_exact_at(seq) {
            t.push("control-plane exact");
        }
        t
    }
}

/// Parse, or refuse. Pure, so every branch is testable without a store.
///
/// ABSENT IS NOT THIS FUNCTION'S JOB. A caller that reads no object must decide
/// what that means for its own question, and for `explain` it means every tier
/// degrades to legacy rather than the plan failing.
pub fn parse(bytes: &[u8]) -> Result<HistoryGuarantees> {
    let raw: serde_json::Value = serde_json::from_slice(bytes)
        .map_err(|e| anyhow::anyhow!("history/guarantees.json is not parseable: {e}"))?;
    let found = raw
        .get("schema_version")
        .and_then(|v| v.as_u64())
        .unwrap_or(SCHEMA_VERSION as u64) as u32;
    if found > SCHEMA_VERSION {
        bail!(
            "history/guarantees.json is schema_version {found}, this reader supports \
             {SCHEMA_VERSION}. Refusing rather than reading a newer object with older \
             rules, because the fields this build ignores are exactly the ones a newer \
             writer added to qualify a guarantee"
        );
    }
    let g: HistoryGuarantees = serde_json::from_value(raw)
        .map_err(|e| anyhow::anyhow!("history/guarantees.json is not parseable: {e}"))?;
    // A frontier of 0 is the shape the Option exists to keep out. Append assigns
    // seq+1, so seq 0 is never a real entry, and a frontier there can only be an
    // absent value that got serialized as a number.
    for (name, v) in [
        ("exact_history_from_seq", g.exact_history_from_seq),
        (
            "exact_timestamp_history_from_seq",
            g.exact_timestamp_history_from_seq,
        ),
        (
            "full_control_history_from_seq",
            g.full_control_history_from_seq,
        ),
    ] {
        if v == Some(0) {
            bail!(
                "history/guarantees.json {name} is 0, and seq 0 is never a real entry \
                 (append assigns seq+1). A zero frontier claims the guarantee holds \
                 over all history including the part written before it existed"
            );
        }
    }
    Ok(g)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_absent_frontier_is_not_a_frontier_at_zero() {
        let g = HistoryGuarantees::default();
        assert!(!g.timestamps_exact_at(0));
        assert!(!g.timestamps_exact_at(u64::MAX));
        assert_eq!(
            g.regime_at(999),
            TimestampRegime::LegacyApproximate { frontier: None },
            "an unrecorded frontier must degrade to legacy, not promise exactness"
        );
        assert!(
            g.tiers_at(999).is_empty(),
            "no frontier recorded means no tier holds"
        );
    }

    #[test]
    fn a_zero_frontier_is_refused_rather_than_believed() {
        for field in [
            "exact_history_from_seq",
            "exact_timestamp_history_from_seq",
            "full_control_history_from_seq",
        ] {
            let body = format!(r#"{{"schema_version":1,"{field}":0}}"#);
            let err = parse(body.as_bytes()).expect_err("a zero frontier must refuse");
            assert!(
                err.to_string().contains(field),
                "the refusal must name the field: {err}"
            );
        }
        // CONTROL: the same shape with a real seq parses, so the rejection is
        // about the VALUE and not about the field being present at all.
        let ok = parse(br#"{"schema_version":1,"exact_history_from_seq":1}"#)
            .expect("a frontier of 1 is legitimate");
        assert_eq!(ok.exact_history_from_seq, Some(1));
    }

    #[test]
    fn a_newer_schema_refuses_rather_than_reading_with_older_rules() {
        let err = parse(br#"{"schema_version":2}"#).expect_err("newer schema must refuse");
        assert!(err.to_string().contains("schema_version 2"), "{err}");
        // CONTROL: the current version, and an absent version, both parse.
        assert!(parse(br#"{"schema_version":1}"#).is_ok());
        assert!(parse(br#"{}"#).is_ok());
    }

    #[test]
    fn the_frontier_is_inclusive_at_its_own_seq() {
        let g = HistoryGuarantees {
            schema_version: 1,
            exact_timestamp_history_from_seq: Some(100),
            ..Default::default()
        };
        assert!(!g.timestamps_exact_at(99), "below the frontier is legacy");
        assert!(
            g.timestamps_exact_at(100),
            "the frontier seq itself is the FIRST exact one, not the last legacy one"
        );
        assert_eq!(g.regime_at(100), TimestampRegime::Exact { from_seq: 100 });
        assert_eq!(
            g.regime_at(99),
            TimestampRegime::LegacyApproximate {
                frontier: Some(100)
            },
            "a legacy answer must still carry the frontier, so an operator can see \
             how far they are from an exact one"
        );
    }

    #[test]
    fn the_three_tiers_are_independent() {
        // Only the data-plane frontier is set, and it is set HIGH. A target
        // above it gets exactly one tier, which is the case that would be wrong
        // if the tiers were derived from each other rather than read.
        let g = HistoryGuarantees {
            schema_version: 1,
            exact_history_from_seq: Some(50),
            ..Default::default()
        };
        assert_eq!(g.tiers_at(60), vec!["data-plane exact"]);
        assert_eq!(g.tiers_at(40), Vec::<&str>::new());

        let all = HistoryGuarantees {
            schema_version: 1,
            exact_history_from_seq: Some(10),
            exact_timestamp_history_from_seq: Some(20),
            full_control_history_from_seq: Some(30),
        };
        assert_eq!(
            all.tiers_at(25),
            vec!["data-plane exact", "timestamp exact"]
        );
        assert_eq!(
            all.tiers_at(30),
            vec!["data-plane exact", "timestamp exact", "control-plane exact"]
        );
    }
}
