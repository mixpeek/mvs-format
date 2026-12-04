//! Parsers for every object in the MSF v1 tree, derived from MSF-SPEC.
//!
//! Each module cites the spec section it implements. Nothing here links the
//! shard: these are second, independent readers, which is the only way the
//! "read your data without us" claim can be true rather than asserted.

pub mod digest;
pub mod generation;
pub mod guarantees;
pub mod lineage;
pub mod manifest;
pub mod meta;
pub mod partition;
pub mod serving;
pub mod shardbin;
pub mod wal;
pub mod wal_entry;
