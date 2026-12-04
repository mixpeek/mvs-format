//! Cluster objects (`MVS_RRC2`, design 7.2): one object per LIRE partition,
//! holding its sub-clusters' code sections, ids, SQ4 rows and f16 rerank rows.
//! The bytes are exactly what `rangeread::build` writes today.

use anyhow::{ensure, Result};

use crate::rangeread::{build, format::ClusterRef};

use super::meta::ObjRef;

/// One partition's live rows, as the compactor hands them over.
#[derive(Clone, Debug)]
pub struct ClusterRows {
    pub dim: usize,
    /// `rangeread::format::METRIC_*`.
    pub metric: u32,
    pub ids: Vec<String>,
    /// `ids.len() x dim`, row-major.
    pub vectors: Vec<f32>,
}

/// Where a row lives in a field: partition, sub-cluster within the
/// partition's object, row within the sub-cluster. Stable for as long as the
/// partition's object is carried forward, which is why the id-index rows and
/// the postings builders address rows by it rather than by head ordinal.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct RowAddr {
    pub pid: u32,
    pub sub: u16,
    pub row: u32,
}

/// What the writer keeps of a placed object to build the head: the object and
/// its sub-clusters' entries and centroids.
#[derive(Clone, Debug, PartialEq)]
pub struct Placed {
    pub pid: u32,
    pub obj: ObjRef,
    pub clusters: Vec<ClusterRef>,
    pub centroids: Vec<Vec<f32>>,
}

/// A written cluster object, with what the caller needs to index its rows:
/// each sub-cluster's ids in row order and its SQ4 rows (what keyword
/// postings copy).
pub struct BlobRec {
    pub placed: Placed,
    pub ids: Vec<Vec<String>>,
    pub sq: Vec<Vec<u8>>,
}

impl BlobRec {
    /// Every row's address, in sub-cluster then row order.
    pub fn addrs(&self) -> impl Iterator<Item = (&str, RowAddr)> + '_ {
        let pid = self.placed.pid;
        self.ids.iter().enumerate().flat_map(move |(s, ids)| {
            ids.iter().enumerate().map(move |(r, id)| {
                (
                    id.as_str(),
                    RowAddr {
                        pid,
                        sub: s as u16,
                        row: r as u32,
                    },
                )
            })
        })
    }
}

/// Encode one partition's object with this build's codes.
pub fn encode(pid: u32, rows: &ClusterRows) -> Result<build::BuiltObject> {
    encode_with(pid, rows, crate::rangeread::codes_for(rows.dim))
}

/// Encode one partition's object with `codes`.
pub fn encode_with(pid: u32, rows: &ClusterRows, codes: build::Codes) -> Result<build::BuiltObject> {
    let d = rows.dim;
    ensure!(d > 0, "cluster rows of dimension 0");
    ensure!(!rows.ids.is_empty(), "partition {pid} has no rows");
    ensure!(
        rows.vectors.len() == rows.ids.len() * d,
        "partition {pid}: {} values for {} rows of {d} dimensions",
        rows.vectors.len(),
        rows.ids.len()
    );
    ensure!(
        rows.ids.iter().all(|id| id.len() <= u16::MAX as usize),
        "partition {pid} holds an id over 65,535 bytes"
    );
    ensure!(
        rows.vectors.iter().all(|x| x.is_finite()),
        "partition {pid} holds a non-finite component"
    );
    let cosine = rows.metric == crate::rangeread::format::METRIC_COSINE;
    let built = build::build_object_codes(
        pid,
        d,
        &rows.ids,
        &rows.vectors,
        cosine,
        build::RR_CLUSTER_TARGET,
        codes,
    );
    ensure!(
        built.clusters.len() <= u16::MAX as usize,
        "partition {pid} splits into {} sub-clusters",
        built.clusters.len()
    );
    Ok(built)
}
