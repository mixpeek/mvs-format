//! the serving chain (MSF-SPEC 3.9), the promotion pointer.
//!
//! One create-only object per promotion at
//! `serving/<ns>/<shard>/{epoch:020}-{seq:010}`, never overwritten. The head is
//! the entry with the highest `(epoch, seq)`, and because the name is
//! zero-padded decimal, lexicographic order IS numeric order and the head comes
//! from a LIST alone.
//!
//! An ABSENT chain is name-identity resolution and is the normal state of a
//! dataset nobody has promoted. This module never treats it as a defect.

use anyhow::{Context, Result};
use serde::Deserialize;

/// The width of each field in an entry name. The two differ because the two
/// `seq` fields count different things: a COMMIT seq is a WAL capture frontier
/// and needs 20, a serving seq is a promotion counter and 3.9 gives it 10.
const EPOCH_WIDTH: usize = 20;
const SEQ_WIDTH: usize = 10;

/// Where one entry sits in the chain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct ServingCoord {
    /// Leading field, so a newer write-surface epoch outranks every seq below.
    pub epoch: u64,
    pub seq: u64,
}

impl ServingCoord {
    /// Parse an entry basename, or `None` if it is not one.
    ///
    /// WIDTH-CHECKED, not merely parsed. A name with the right digits and the
    /// wrong padding sorts differently from every correctly-named sibling, so
    /// accepting it would put the head somewhere the writer never intended —
    /// and this validator would then confirm the wrong prefix as served.
    pub fn parse(name: &str) -> Option<Self> {
        let (e, s) = name.split_once('-')?;
        if e.len() != EPOCH_WIDTH || s.len() != SEQ_WIDTH {
            return None;
        }
        if !e.bytes().chain(s.bytes()).all(|b| b.is_ascii_digit()) {
            return None;
        }
        Some(ServingCoord {
            epoch: e.parse().ok()?,
            seq: s.parse().ok()?,
        })
    }
}

/// One promotion: which prefix serves, and the lineage served there.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ServingEntry {
    /// The physical prefix that serves. OPAQUE by design (3.9), so the
    /// fork-placement convention can change without touching resolution.
    #[serde(default)]
    pub prefix: String,
    /// The lineage served there. I11 ties this back to a lineage record.
    #[serde(default)]
    pub history_id: String,
    #[serde(default)]
    pub promoted_at: String,
    #[serde(default)]
    pub boot_id: String,
}

pub fn parse(bytes: &[u8]) -> Result<ServingEntry> {
    serde_json::from_slice(bytes).context("parsing a serving-chain entry")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_head_is_the_lexicographic_last_because_names_are_padded() {
        let mut names = vec![
            "00000000000000000007-0000000010".to_string(),
            "00000000000000000007-0000000009".to_string(),
            "00000000000000000008-0000000000".to_string(),
        ];
        // Only the third is a valid 20-10 name; the first two are 20-10 too.
        names.sort();
        assert_eq!(names.last().unwrap(), "00000000000000000008-0000000000");
    }

    #[test]
    fn a_wrongly_padded_name_does_not_parse() {
        assert!(ServingCoord::parse("00000000000000000007-0000000003").is_some());
        for bad in [
            "7-3",
            "00000000000000000007-3",
            "7-0000000003",
            "00000000000000000007-00000000003",
            "0000000000000000000x-0000000003",
            "00000000000000000007",
        ] {
            assert!(
                ServingCoord::parse(bad).is_none(),
                "{bad:?} must not parse as a coordinate"
            );
        }
    }

    #[test]
    fn an_entry_parses_every_field() {
        let e = parse(
            br#"{"prefix":"snapshots/n/s@h9","history_id":"h9",
                 "promoted_at":"2026-09-04T00:00:00Z","boot_id":"b7"}"#,
        )
        .unwrap();
        assert_eq!(e.prefix, "snapshots/n/s@h9");
        assert_eq!(e.history_id, "h9");
        assert_eq!(e.promoted_at, "2026-09-04T00:00:00Z");
        assert_eq!(e.boot_id, "b7");
    }
}
