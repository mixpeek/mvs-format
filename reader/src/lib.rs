//! `msf-read` — a standalone reader for the .mvs snapshot format (MSF v1).
//!
//! Mixpeek's docs make a claim: hand a customer their `.mvs` prefix
//! and the spec, and they can read their data without us. A claim like that is
//! only true if something actually reads the format without linking the shard,
//! so this crate does not depend on `mvs-shard` and must not start.
//!
//! The parsers here are SECOND readers, written from MSF-SPEC rather than by
//! sharing code with the writer. That is deliberate and it is the value: a
//! shared parser agrees with the writer by construction and can therefore never
//! detect that the spec is wrong. This one already has. The § 3.4 byte table was
//! corrected on 2026-09-02 after a draft placed `partition_id` at offset 0 and
//! shifted every field by eight bytes; anything built from the old table read
//! garbage, and only an independent implementation would have noticed.
//!
//! The round-trip test that pins the two parsers together lives in shard-rs and
//! depends on this crate, never the reverse.

pub mod format;
pub mod fsck;
pub mod history;
pub mod homes;
pub mod immutable;
pub mod inspect;
pub mod plan;
pub mod prefix;
pub mod snapshots;
pub mod v2;

/// Process exit codes, following this repo's three-way convention (the same
/// shape `scripts/graft-push.sh` documents: pushed / refused / broke).
///
/// The THIRD code is the load-bearing one. A validator that cannot distinguish
/// "I checked and found problems" from "I could not check" reports its own
/// blindness as a verdict, and every incident in this repo's memory that began
/// with a confident zero began exactly there.
pub mod exit {
    /// Every invariant checked, no findings.
    pub const CLEAN: i32 = 0;
    /// Checks ran and produced findings.
    pub const FINDINGS: i32 = 1;
    /// The instrument failed: the prefix could not be read, an object could not
    /// be parsed at all, or a check could not run. NOT a verdict about the data.
    pub const INSTRUMENT_FAILURE: i32 = 2;
}
