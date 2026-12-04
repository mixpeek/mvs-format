//! lineage records (MSF-SPEC 3.7).
//!
//! One record per WAL history lineage, written create-only at the mint that
//! decided the `history_id` and never rewritten. The records are what make the
//! lineage TREE walkable: `owner.json` holds one lineage at a time, so its
//! `parent_history_id` edge survives only until the next mint, and after
//! A forks to B forks to C nothing on that document says what A was.
//!
//! Parsed here rather than in `fsck` so the CLI's inspect verbs can read a
//! record without pulling the whole validator in.

use anyhow::{Context, Result};
use serde::Deserialize;

/// One lineage's mint-time facts.
///
/// Every field is what the MINT knew. A later boot reading this must not treat
/// `boot_id` or `minted_at` as anything about itself.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct LineageRecord {
    /// The lineage this one was minted from. `None` ends a chain.
    #[serde(default)]
    pub parent_history_id: Option<String>,
    /// Seq in the PARENT's numbering that this lineage restarts from; 0 when
    /// there is no parent.
    #[serde(default)]
    pub fork_seq: u64,
    #[serde(default)]
    pub minted_at: String,
    #[serde(default)]
    pub boot_id: String,
}

pub fn parse(bytes: &[u8]) -> Result<LineageRecord> {
    serde_json::from_slice(bytes).context("parsing a lineage record")
}

/// The `history_id` a shard's `owner.json` currently publishes, and the single
/// parent edge it carries.
///
/// `history_id` is `None` while a leg is still recovering, which is a real
/// state and not a defect: absence is what makes `WalTail` refuse to serve a
/// tail, so a validator must not report it as a missing lineage.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct OwnerLineage {
    #[serde(default)]
    pub history_id: Option<String>,
    #[serde(default)]
    pub parent_history_id: Option<String>,
}

pub fn parse_owner(bytes: &[u8]) -> Result<OwnerLineage> {
    serde_json::from_slice(bytes).context("parsing wal owner.json")
}
