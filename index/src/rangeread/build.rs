//! Build one cluster object from one LIRE partition:
//! split the partition's live rows into sub-clusters of about
//! `RR_CLUSTER_TARGET` by k-means, then lay each sub-cluster out as a RaBitQ
//! code section and a block of f16 rerank rows.

use super::format::{
    encode_code_section, encode_ids_section, encode_object, put_rerank_row, put_sq4_row, row_bytes,
    ClusterRef, SubClusterBytes,
};
use crate::index::rabitq::RaBitQCodebook;

/// Rows a sub-cluster aims for: 2,535 clusters at 1M points. Smaller clusters
/// rank tighter, which is what lets a byte-budgeted probe reach exact answers;
/// the head grows with the count, and 400 is where head plus probe stay under
/// the 5 MB cold read on the 1M fixture.
pub const RR_CLUSTER_TARGET: usize = 400;
const KMEANS_ITERS: usize = 8;

/// A built object and its sub-clusters' centroids and offsets, plus each
/// sub-cluster's SQ4 rows and ids (what the attribute postings of the range-read layout
/// are built from).
pub struct BuiltObject {
    pub bytes: Vec<u8>,
    pub clusters: Vec<ClusterRef>,
    pub centroids: Vec<Vec<f32>>,
    pub sq: Vec<Vec<u8>>,
    pub ids: Vec<Vec<String>>,
}

/// Spherical k-means for cosine (centroids normalised, assignment by dot),
/// plain k-means otherwise. Deterministic: seeded from `seed`.
pub fn kmeans(rows: &[f32], dim: usize, k: usize, cosine: bool, seed: u64) -> (Vec<Vec<f32>>, Vec<usize>) {
    kmeans_iters(rows, dim, k, cosine, seed, KMEANS_ITERS)
}

/// Each row's nearest centroid: the largest dot product for cosine (spherical k-means; the centroids are unit
/// vectors), the smallest squared distance otherwise. Rows go in blocks through a matrix product with the
/// centroids, blocks split across cores; ties go to the lower index, as a serial scan would.
pub fn assign_nearest(rows: &[f32], dim: usize, cents: &[Vec<f32>], cosine: bool) -> Vec<usize> {
    use rayon::prelude::*;
    const BLOCK: usize = 1024;
    let k = cents.len();
    if k == 0 {
        return vec![0; rows.len() / dim];
    }
    let c = ndarray::Array2::from_shape_fn((dim, k), |(d, j)| cents[j][d]);
    let half_norms: Vec<f32> = cents.iter().map(|v| 0.5 * v.iter().map(|x| x * x).sum::<f32>()).collect();
    rows.par_chunks(BLOCK * dim)
        .flat_map_iter(|block| {
            let m = block.len() / dim;
            let x = ndarray::ArrayView2::from_shape((m, dim), block).expect("rows are dim wide");
            let s = x.dot(&c);
            (0..m)
                .map(|i| {
                    let r = s.row(i);
                    let mut best = (0usize, f32::NEG_INFINITY);
                    for j in 0..k {
                        // argmin |x - c|^2 = argmax (x.c - |c|^2 / 2)
                        let v = if cosine { r[j] } else { r[j] - half_norms[j] };
                        if v > best.1 {
                            best = (j, v);
                        }
                    }
                    best.0
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

/// [`kmeans`] with at most `iters` update rounds.
pub fn kmeans_iters(
    rows: &[f32],
    dim: usize,
    k: usize,
    cosine: bool,
    seed: u64,
    iters: usize,
) -> (Vec<Vec<f32>>, Vec<usize>) {
    let n = rows.len() / dim;
    // No rows: no centroid to pick and nothing to assign. Every pick below
    // indexes a real row, so an empty input would slice past its end.
    if n == 0 {
        return (Vec::new(), Vec::new());
    }
    let k = k.clamp(1, n.max(1));
    let row = |i: usize| &rows[i * dim..(i + 1) * dim];
    // Evenly strided initial picks, rotated by the seed, so the result does not
    // depend on a random source and every pick is a real row.
    let mut cents: Vec<Vec<f32>> = (0..k)
        .map(|j| row(((j * n) / k + seed as usize) % n.max(1)).to_vec())
        .collect();
    let normalise = |v: &mut Vec<f32>| {
        let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt();
        if norm > 0.0 {
            v.iter_mut().for_each(|x| *x /= norm);
        }
    };
    if cosine {
        cents.iter_mut().for_each(normalise);
    }
    // The assignment is the cost (rows x centroids x dim a pass); it runs as
    // blocked matrix products split across cores ([`assign_nearest`]).
    let mut assign: Vec<usize> = assign_nearest(rows, dim, &cents, cosine);
    for _ in 0..iters {
        let mut sums = vec![vec![0.0f32; dim]; k];
        let mut counts = vec![0usize; k];
        for (i, &a) in assign.iter().enumerate() {
            counts[a] += 1;
            for (s, x) in sums[a].iter_mut().zip(row(i)) {
                *s += x;
            }
        }
        for j in 0..k {
            if counts[j] == 0 {
                continue;
            }
            let c = &mut sums[j];
            if cosine {
                normalise(c);
            } else {
                c.iter_mut().for_each(|x| *x /= counts[j] as f32);
            }
            cents[j] = std::mem::take(c);
        }
        // The assignment is always recomputed against the centroids that will
        // be published, so every row sits in the cluster whose centroid is
        // nearest it: a query equal to a stored row probes that row's cluster
        // first.
        let next: Vec<usize> = assign_nearest(rows, dim, &cents, cosine);
        let changed = next != assign;
        assign = next;
        if !changed {
            break;
        }
    }
    (cents, assign)
}

/// Build the cluster object for partition `pid` from its live rows, at
/// [`RR_CLUSTER_TARGET`] rows a sub-cluster.
pub fn build_object(
    pid: u32,
    dim: usize,
    ids: &[String],
    rows: &[f32],
    cosine: bool,
) -> BuiltObject {
    build_object_with(pid, dim, ids, rows, cosine, RR_CLUSTER_TARGET)
}

/// [`build_object`] with the sub-cluster size given.
pub fn build_object_with(
    pid: u32,
    dim: usize,
    ids: &[String],
    rows: &[f32],
    cosine: bool,
    target: usize,
) -> BuiltObject {
    build_object_codes(pid, dim, ids, rows, cosine, target, super::codes_for(dim))
}

/// Which code sections an object carries (the field's `codes` tag).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codes {
    /// `rabitq1`: sign codes over the padded power-of-two rotation.
    Padded,
    /// `rabitq1pr`: dimension-exact codes of the residual to the int8
    /// centroid (`rangeread::packed`). Needs `packed::usable(dim)`.
    PackedResidual,
    /// `rq4`: 4-bit codes of the rotated residual to the int8 centroid (`rangeread::rq4`). Needs
    /// `packed::usable(dim)`. The object's SQ4 sections are left empty: these codes replace them.
    Rq4,
}

impl Codes {
    pub fn tag(self) -> &'static str {
        match self {
            Codes::Padded => "rabitq1",
            Codes::PackedResidual => "rabitq1pr",
            Codes::Rq4 => "rq4",
        }
    }

    pub fn from_tag(t: Option<&str>) -> anyhow::Result<Self> {
        match t {
            None | Some("rabitq1") => Ok(Codes::Padded),
            Some("rabitq1pr") => Ok(Codes::PackedResidual),
            Some("rq4") => Ok(Codes::Rq4),
            Some(other) => anyhow::bail!("unknown codes tag {other}"),
        }
    }
}

/// [`build_object_with`] with the code sections chosen.
pub fn build_object_codes(
    pid: u32,
    dim: usize,
    ids: &[String],
    rows: &[f32],
    cosine: bool,
    target: usize,
    codes_kind: Codes,
) -> BuiltObject {
    let n = ids.len();
    let k = n.div_ceil(target.max(1)).max(1);
    let (cents, assign) = kmeans(rows, dim, k, cosine, pid as u64);
    build_object_from(pid, dim, ids, rows, &cents, &assign, codes_kind)
}

/// One object from rows already assigned to sub-clusters: `assign[i]` indexes `cents`. Empty sub-clusters are
/// left out.
pub fn build_object_from(
    pid: u32,
    dim: usize,
    ids: &[String],
    rows: &[f32],
    cents: &[Vec<f32>],
    assign: &[usize],
    codes_kind: Codes,
) -> BuiltObject {
    let packed = match codes_kind {
        Codes::PackedResidual | Codes::Rq4 => {
            Some(super::packed::PackedRotation::new(dim).expect("packed codes need dim % 64 == 0"))
        }
        Codes::Padded => None,
    };
    let n = ids.len();
    let codebook = RaBitQCodebook::new(dim);
    let mut members: Vec<Vec<usize>> = vec![Vec::new(); cents.len()];
    for (i, &a) in assign.iter().enumerate() {
        members[a].push(i);
    }
    let mut subs = Vec::new();
    let mut centroids = Vec::new();
    let mut sq_sections = Vec::new();
    let mut sub_ids = Vec::new();
    for (j, m) in members.iter().enumerate() {
        if m.is_empty() {
            continue;
        }
        let mut block = ndarray::Array2::<f32>::zeros((m.len(), dim));
        for (r, &i) in m.iter().enumerate() {
            block
                .row_mut(r)
                .as_slice_mut()
                .expect("contiguous row")
                .copy_from_slice(&rows[i * dim..(i + 1) * dim]);
        }
        let code = match &packed {
            Some(rot) if codes_kind == Codes::Rq4 => {
                let c = super::format::centroid_i8(&cents[j]);
                super::rq4::encode(rot, block.as_slice().expect("contiguous block"), &c).encode()
            }
            Some(rot) => {
                // Against the centroid as the head will decode it.
                let c = super::format::centroid_i8(&cents[j]);
                rot.encode(block.as_slice().expect("contiguous block"), &c)
                    .encode()
            }
            None => {
                let codes = codebook.encode(&block);
                encode_code_section(&codes.bits, &codes.norms_sq)
            }
        };
        let id_refs: Vec<&str> = m.iter().map(|&i| ids[i].as_str()).collect();
        let max_id = id_refs.iter().map(|s| s.len()).max().unwrap_or(0);
        let stride = row_bytes(dim, max_id);
        let mut rerank = Vec::with_capacity(m.len() * stride);
        let mut sq = Vec::with_capacity(m.len() * super::format::sq4_row_bytes(dim));
        for &i in m {
            put_rerank_row(&mut rerank, &rows[i * dim..(i + 1) * dim], &ids[i], max_id);
            if codes_kind != Codes::Rq4 {
                put_sq4_row(&mut sq, &rows[i * dim..(i + 1) * dim]);
            }
        }
        centroids.push(cents[j].clone());
        subs.push(SubClusterBytes {
            code,
            ids: encode_ids_section(&id_refs),
            sq: sq.clone(),
            rerank,
            row_bytes: stride as u32,
            n: m.len() as u32,
        });
        sq_sections.push(sq);
        sub_ids.push(id_refs.iter().map(|s| s.to_string()).collect());
    }
    debug_assert_eq!(subs.iter().map(|s| s.n as usize).sum::<usize>(), n);
    let (bytes, clusters) = encode_object(pid, dim as u32, &subs);
    BuiltObject {
        bytes,
        clusters,
        centroids,
        sq: sq_sections,
        ids: sub_ids,
    }
}
