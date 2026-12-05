//! The range-read layout of spec part B: heads, cluster objects, RaBitQ codes and f16 rerank rows.
//!
//! Ported from the MVS shard (`shard-rs/src/rangeread`); this crate is now where the layout's code lives.

pub mod build;
pub mod format;
pub mod packed;
pub mod rq4;
pub mod tags;

pub use format::{Head, ObjectRef};

/// Bits a head stores each centroid component in. 8: on Cohere 768-d at 1M, 4-bit centroids misorder the probe
/// and cost 7 to 9 points of recall@10 at a given probe width.
pub const CENTROID_BITS: u32 = 8;

/// The code sections this build writes where the dimension allows ([`codes_for`]).
pub const CODES: build::Codes = build::Codes::Padded;

/// The code sections a field of `dim` dimensions is built with.
pub fn codes_for(dim: usize) -> build::Codes {
    match CODES {
        build::Codes::PackedResidual if packed::usable(dim) => build::Codes::PackedResidual,
        build::Codes::Rq4 if packed::usable(dim) => build::Codes::Rq4,
        _ => build::Codes::Padded,
    }
}

/// Code-section bytes a cold dense query reads by default at 1,000,000 rows (spec B.9.2).
pub const DEFAULT_CODE_BUDGET: u64 = 13_600_000;

/// [`DEFAULT_CODE_BUDGET`] up to 1M rows, then growing with the square root of the row count.
pub fn default_code_budget(rows: u64) -> u64 {
    let millions = rows as f64 / 1e6;
    (DEFAULT_CODE_BUDGET as f64 * millions.sqrt().max(1.0)) as u64
}

/// The probe width a head records for readers that ask for a count instead of a budget.
pub const DEFAULT_NPROBE: u32 = 24;
