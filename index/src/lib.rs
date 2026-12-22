//! mvs-index: write and search the index objects of an MVS v2 generation (spec part B), with no server.
//!
//! The kernels (`index`, `rangeread`, `v2::segment`) are the MVS shard's, moved here so this repository is the
//! format's system of record. [`gen`] builds a generation from rows and [`search`] answers a query from object
//! storage by ranged reads, as spec B.9 describes.

pub mod index;
pub mod muvera;
pub mod rangeread;
pub mod v2;
pub mod gen;
pub mod search;
pub mod store;
pub mod wal;
